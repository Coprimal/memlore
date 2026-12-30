//! The rules of the Windows Hello key store: which install owns the os_kek,
//! and what each failure means to the engine. No Windows call in here: they
//! come in through [`HelloBinding`], so the rules are tested on every OS and no
//! test can open a Hello prompt. The real binding is in `windows.rs`.
//!
//! The NSIS and the Microsoft Store install share one vault, one boot slot
//! (`os_kek_wrapped_master`) and one Hello credential. Each has a blob file of
//! its own (`commands::hello_kek`), and the install whose blob exists owns the
//! slot.

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use memlore_engine::vault::OsKekError;
use zeroize::Zeroizing;

use crate::app_identity::hello_blob_file_name;
use crate::commands::hello_kek::{self, HelloBlobError, HelloSignature};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelloError {
    /// The user closed the prompt, or chose the password instead.
    Cancelled,
    /// Hello is set up and has no credential of this name.
    NotFound,
    /// Hello is not set up, or Windows cannot say.
    NotSetUp,
    Other(String),
}

pub struct SignedChallenge {
    /// The credential's public key: X.509 SubjectPublicKeyInfo, DER.
    pub public_key: Vec<u8>,
    pub signature: Zeroizing<Vec<u8>>,
}

/// The Windows Hello calls the store needs.
pub(crate) trait HelloBinding {
    /// Creates the credential, replacing an existing one, and returns its public
    /// key in the form of [`SignedChallenge::public_key`]. Prompts.
    fn create(&self, name: &str) -> Result<Vec<u8>, HelloError>;
    /// Signs `challenge` with the credential. Prompts.
    fn sign(&self, name: &str, challenge: &[u8]) -> Result<SignedChallenge, HelloError>;
    /// Deletes the credential. A missing one is not an error.
    fn delete(&self, name: &str) -> Result<(), HelloError>;
}

/// The key store of one install.
pub(crate) struct HelloKeyStore<B> {
    binding: B,
    credential: &'static str,
    own_blob: PathBuf,
    other_blob: PathBuf,
}

impl<B: HelloBinding> HelloKeyStore<B> {
    /// `packaged`: this is the Microsoft Store install, not the NSIS one.
    pub(crate) fn new(
        binding: B,
        data_dir: &Path,
        credential: &'static str,
        packaged: bool,
    ) -> Self {
        Self {
            binding,
            credential,
            own_blob: data_dir.join(hello_blob_file_name(packaged)),
            other_blob: data_dir.join(hello_blob_file_name(!packaged)),
        }
    }

    /// Takes ownership: whatever credential and blobs exist are replaced. A
    /// credential is never adopted, because another program may have made it.
    ///
    /// A failure leaves the blob files as they were. Once the credential is
    /// replaced the old ones no longer open, and `retrieve` says `Other` for them.
    /// If Windows drops the old credential before the create prompt is answered
    /// (not verified), a cancelled prompt leaves none: `retrieve` in the install
    /// with the old blob then says `NotFound`, which is true.
    pub(crate) fn store(&self, kek: &[u8; 32]) -> Result<(), String> {
        let public_key = self
            .binding
            .create(self.credential)
            .map_err(|e| binding_error(e).to_string())?;
        let signature = self
            .sign(hello_kek::new_salt(), Some(&public_key))
            .map_err(|e| e.to_string())?;
        let blob = hello_kek::seal(kek, &signature, self.credential);
        // Ours first, then the other one: `retrieve` in the other install must
        // never find both missing.
        replace_file(&self.own_blob, &blob)
            .map_err(|e| format!("could not write the Windows Hello key file: {e}"))?;
        if let Err(e) = remove_file(&self.other_blob) {
            // Harmless: it was made for the credential that is gone now.
            log::warn!("Windows Hello: the other install's key file stays: {e}");
        }
        Ok(())
    }

    pub(crate) fn retrieve(&self) -> Result<Zeroizing<Vec<u8>>, OsKekError> {
        let blob = match std::fs::read(&self.own_blob) {
            Ok(blob) => blob,
            // Look for the other blob only after our own: `store` in the other
            // install writes its blob before it deletes ours.
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Err(match exists(&self.other_blob) {
                    Ok(false) => OsKekError::NotFound,
                    Ok(true) => OsKekError::Unavailable,
                    Err(e) => unreadable(e),
                })
            }
            Err(e) => return Err(unreadable(e)),
        };
        let salt = hello_kek::blob_salt(&blob).map_err(blob_error)?;
        let signature = self.sign(salt, None)?;
        hello_kek::open(&blob, &signature, self.credential).map_err(blob_error)
    }

    /// Deletes this install's blob, and the shared credential only when the
    /// other install has no blob that needs it.
    pub(crate) fn remove(&self) -> Result<(), String> {
        remove_file(&self.own_blob)
            .map_err(|e| format!("could not delete the Windows Hello key file: {e}"))?;
        match exists(&self.other_blob) {
            Ok(false) => self
                .binding
                .delete(self.credential)
                .map_err(|e| binding_error(e).to_string()),
            Ok(true) => Ok(()),
            Err(e) => {
                log::warn!("Windows Hello: credential kept, the other install is unknown: {e}");
                Ok(())
            }
        }
    }

    /// Whether the other install owns the os_kek and this one does not.
    pub(crate) fn held_by_other_install(&self) -> bool {
        matches!(
            (exists(&self.own_blob), exists(&self.other_blob)),
            (Ok(false), Ok(true))
        )
    }

    /// `created`: the public key of the credential that must do it. Any program
    /// of the user can put another one in its place between two calls.
    fn sign(
        &self,
        salt: [u8; hello_kek::SALT_LEN],
        created: Option<&[u8]>,
    ) -> Result<HelloSignature, OsKekError> {
        let signed = self
            .binding
            .sign(self.credential, &hello_kek::challenge(&salt))
            .map_err(binding_error)?;
        if created.is_some_and(|key| key != signed.public_key) {
            return Err(OsKekError::Other(
                "another program replaced the Windows Hello credential".to_string(),
            ));
        }
        HelloSignature::accept(&signed.public_key, &salt, signed.signature).map_err(blob_error)
    }
}

/// `NotFound` stays certain on this path: the binding answers `NotSetUp` when
/// it cannot tell a missing credential from Hello not being set up.
fn binding_error(e: HelloError) -> OsKekError {
    match e {
        HelloError::Cancelled => OsKekError::Cancelled,
        HelloError::NotFound => OsKekError::NotFound,
        HelloError::NotSetUp => OsKekError::Unavailable,
        HelloError::Other(why) => OsKekError::Other(why),
    }
}

/// Never `NotFound`: the credential is there, and a newer Memlore or the other
/// install may still open the blob.
fn blob_error(e: HelloBlobError) -> OsKekError {
    let why = match e {
        HelloBlobError::UnsupportedVersion => return OsKekError::Unavailable,
        HelloBlobError::Corrupt => "the Windows Hello key file is damaged".to_string(),
        HelloBlobError::SignatureRefused(why) => why,
        HelloBlobError::WrongKey => {
            "the Windows Hello key file does not fit the current credential".to_string()
        }
    };
    OsKekError::Other(why)
}

fn unreadable(e: std::io::Error) -> OsKekError {
    OsKekError::Other(format!("could not read the Windows Hello key file: {e}"))
}

/// A missing file is certain only in a folder that is there: Windows answers "not
/// found" for a network drive that dropped as well.
fn exists(path: &Path) -> std::io::Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let dir = path.parent().ok_or(ErrorKind::InvalidInput)?;
            dir.metadata().map(|_| false)
        }
        Err(e) => Err(e),
    }
}

fn remove_file(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Replaces `path` in one step: a half-written blob would lose the key.
fn replace_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().ok_or(ErrorKind::InvalidInput)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use rsa::pkcs8::EncodePublicKey;
    use rsa::BoxedUint;
    use tempfile::TempDir;

    use super::*;

    const NAME: &str = "app.memlore.test.os-kek";
    const NSIS: bool = false;
    const STORE: bool = true;

    /// Throwaway primes (OpenSSL): the first with any other one is a key.
    const PRIMES: [&str; 4] = [
        "fedef32b6339da2024358d8dbd1aeb8c89651487c940d632f5573086a88471f8\
         dee022f69bd716fd595fc171bcd7d498cf8496b66753c56b6ab38a7665aa7d89",
        "c61158e0d823e8e218fd64524e9a3e56227a8d99ba4dc7d8069dc963c2003a66\
         8f14d59ceafaab6f1f3fb7649bdaa1b4eeb7577da3f38047485fb7cf3f232613",
        "f11437a79d8d9b3c4bf514d78c4ad1c3a2369b182843fd9751f73956a150473a\
         226dc93e8c3d88118c7166bcc656ab2757f49f2b9e58dac83f6ed9ce4ed0d641",
        "f59c03f89f39e8e7e012f0086b92c590b1a303825a0aaddac92fbbbd4e4d4e44\
         6f25a7fb915a759f04c37e4ded1c0a1bb8f5931514fe49269a73a5b43566f51b",
    ];

    fn rsa_key(which: usize) -> rsa::PrivateKey {
        let prime =
            |i: usize| BoxedUint::from_be_slice(&hex::decode(PRIMES[i]).unwrap(), 512).unwrap();
        rsa::PrivateKey::from_p_q(prime(0), prime(1 + which), BoxedUint::from(65537u64)).unwrap()
    }

    /// Windows Hello of one user: one credential, seen by both installs. Every
    /// `create` makes another key than the one before.
    #[derive(Default)]
    struct FakeHello {
        credential: Cell<Option<usize>>,
        created: Cell<usize>,
        prompts: Cell<u32>,
        create_fails: RefCell<Option<HelloError>>,
        sign_fails: RefCell<Option<HelloError>>,
        other_scheme: Cell<bool>,
        /// Another program replaces the credential right after `create`.
        replaced_after_create: Cell<bool>,
    }

    impl FakeHello {
        fn public_key(&self) -> Vec<u8> {
            let key = rsa_key(self.credential.get().unwrap()).to_public_key();
            key.to_public_key_der().unwrap().as_bytes().to_vec()
        }

        fn replace_credential(&self) {
            self.credential
                .set(Some(self.created.get() % (PRIMES.len() - 1)));
            self.created.set(self.created.get() + 1);
        }
    }

    impl HelloBinding for &FakeHello {
        fn create(&self, name: &str) -> Result<Vec<u8>, HelloError> {
            assert_eq!(name, NAME);
            self.prompts.set(self.prompts.get() + 1);
            if let Some(e) = self.create_fails.borrow().clone() {
                return Err(e);
            }
            self.replace_credential();
            let public_key = self.public_key();
            if self.replaced_after_create.get() {
                self.replace_credential();
            }
            Ok(public_key)
        }

        fn sign(&self, name: &str, challenge: &[u8]) -> Result<SignedChallenge, HelloError> {
            assert_eq!(name, NAME);
            self.prompts.set(self.prompts.get() + 1);
            if let Some(e) = self.sign_fails.borrow().clone() {
                return Err(e);
            }
            let key = rsa_key(self.credential.get().ok_or(HelloError::NotFound)?);
            let mut signature = key.pkcs1v15_sign::<rsa::sha2::Sha256>(challenge).unwrap();
            if self.other_scheme.get() {
                signature[0] ^= 1;
            }
            Ok(SignedChallenge {
                public_key: self.public_key(),
                signature: Zeroizing::new(signature),
            })
        }

        fn delete(&self, name: &str) -> Result<(), HelloError> {
            assert_eq!(name, NAME);
            self.credential.set(None);
            Ok(())
        }
    }

    /// One user's PC with both installs on one vault.
    struct Pc {
        dir: TempDir,
        hello: FakeHello,
    }

    impl Pc {
        fn new() -> Self {
            let dir = TempDir::new().unwrap();
            // The MCP server tests set the process umask to 0177 for one
            // bind (`mcp/server.rs`); a folder made in that moment cannot
            // be entered.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
                    .unwrap();
            }
            Self {
                dir,
                hello: FakeHello::default(),
            }
        }

        fn install(&self, packaged: bool) -> HelloKeyStore<&FakeHello> {
            HelloKeyStore::new(&self.hello, self.dir.path(), NAME, packaged)
        }

        fn blob(&self, packaged: bool) -> PathBuf {
            self.dir.path().join(hello_blob_file_name(packaged))
        }

        fn edit_blob(&self, packaged: bool, edit: fn(&mut Vec<u8>)) {
            let mut blob = std::fs::read(self.blob(packaged)).unwrap();
            edit(&mut blob);
            std::fs::write(self.blob(packaged), blob).unwrap();
        }

        /// A folder in the blob's place: it cannot be read, replaced or deleted
        /// as a file.
        fn block_blob(&self, packaged: bool) {
            let _ = std::fs::remove_file(self.blob(packaged));
            std::fs::create_dir(self.blob(packaged)).unwrap();
        }

        /// What `retrieve` answers: "key <first byte>", or the kind of error.
        fn retrieve(&self, packaged: bool) -> String {
            answer(self.install(packaged).retrieve())
        }
    }

    fn answer(result: Result<Zeroizing<Vec<u8>>, OsKekError>) -> String {
        match result {
            Ok(kek) => format!("key {}", kek[0]),
            Err(OsKekError::NotFound) => "NotFound".into(),
            Err(OsKekError::Unavailable) => "Unavailable".into(),
            Err(OsKekError::Cancelled) => "Cancelled".into(),
            Err(OsKekError::Other(_)) => "Other".into(),
        }
    }

    /// `NotFound` makes the engine wipe the shared boot slot for good, so it is
    /// allowed for a key that is certainly gone and for nothing else.
    #[test]
    fn retrieve_says_not_found_only_when_the_key_is_gone_for_good() {
        type Break = fn(&Pc);
        let cases: &[(&str, Break, &str)] = &[
            ("nothing broken", |_| {}, "key 1"),
            (
                "no blob in either install",
                |pc| std::fs::remove_file(pc.blob(NSIS)).unwrap(),
                "NotFound",
            ),
            (
                "only the other install has a blob",
                |pc| std::fs::rename(pc.blob(NSIS), pc.blob(STORE)).unwrap(),
                "Unavailable",
            ),
            (
                "credential gone",
                |pc| pc.hello.credential.set(None),
                "NotFound",
            ),
            (
                "credential gone, and a blob in both installs",
                |pc| {
                    std::fs::copy(pc.blob(NSIS), pc.blob(STORE)).unwrap();
                    pc.hello.credential.set(None);
                },
                "NotFound",
            ),
            (
                "data folder gone, like a network drive that dropped",
                |pc| std::fs::remove_dir_all(pc.dir.path()).unwrap(),
                "Other",
            ),
            (
                "Hello not set up",
                |pc| *pc.hello.sign_fails.borrow_mut() = Some(HelloError::NotSetUp),
                "Unavailable",
            ),
            (
                "prompt dismissed",
                |pc| *pc.hello.sign_fails.borrow_mut() = Some(HelloError::Cancelled),
                "Cancelled",
            ),
            (
                "Windows error",
                |pc| *pc.hello.sign_fails.borrow_mut() = Some(HelloError::Other("5".into())),
                "Other",
            ),
            (
                "credential replaced by another program",
                |pc| pc.hello.replace_credential(),
                "Other",
            ),
            (
                "signature of another scheme",
                |pc| pc.hello.other_scheme.set(true),
                "Other",
            ),
            (
                "blob of a newer Memlore",
                |pc| pc.edit_blob(NSIS, |blob| blob[4] = 2),
                "Unavailable",
            ),
            (
                "blob cut short",
                |pc| pc.edit_blob(NSIS, |blob| blob.truncate(40)),
                "Other",
            ),
            ("blob unreadable", |pc| pc.block_blob(NSIS), "Other"),
        ];
        for (what, break_it, expected) in cases {
            let pc = Pc::new();
            pc.install(NSIS).store(&[1; 32]).unwrap();
            break_it(&pc);
            assert_eq!(pc.retrieve(NSIS), *expected, "{what}");
        }
    }

    /// STOP 2, points 2 and 9: the install that enables Hello replaces the
    /// credential and the other install's blob, whatever was left behind.
    #[test]
    fn enabling_takes_ownership_and_never_adopts_a_credential() {
        let pc = Pc::new();
        // Leftovers without a boot slot, and a credential someone else made.
        std::fs::write(pc.blob(NSIS), b"leftover").unwrap();
        std::fs::write(pc.blob(STORE), b"leftover").unwrap();
        pc.hello.replace_credential();

        pc.install(NSIS).store(&[1; 32]).unwrap();
        assert_eq!(pc.retrieve(NSIS), "key 1");
        assert_eq!(pc.hello.created.get(), 2, "the credential must be replaced");
        assert!(!pc.install(NSIS).held_by_other_install());

        let prompts = pc.hello.prompts.get();
        assert_eq!(pc.retrieve(STORE), "Unavailable");
        assert_eq!(pc.hello.prompts.get(), prompts, "nothing to prompt for");
        assert!(pc.install(STORE).held_by_other_install());

        let old_blob = std::fs::read(pc.blob(NSIS)).unwrap();
        pc.install(STORE).store(&[2; 32]).unwrap();
        assert_eq!(pc.retrieve(STORE), "key 2");
        assert_eq!(pc.retrieve(NSIS), "Unavailable");
        assert!(pc.install(NSIS).held_by_other_install());
        assert!(!pc.install(STORE).held_by_other_install());

        // An old blob that comes back (backup, roaming profile) must not give the
        // engine an os_kek that does not fit the slot: it would wipe the slot.
        std::fs::write(pc.blob(NSIS), old_blob).unwrap();
        assert_eq!(pc.retrieve(NSIS), "Other");
    }

    /// The other install owns Hello, and enabling here stops at each step.
    #[test]
    fn a_failure_while_enabling_never_reads_as_a_missing_key() {
        type Break = fn(&Pc);
        // (what fails, how, store() succeeds, then here, then the other install)
        let cases: &[(&str, Break, bool, &str, &str)] = &[
            (
                "create dismissed",
                |pc| *pc.hello.create_fails.borrow_mut() = Some(HelloError::Cancelled),
                false,
                "Unavailable",
                "key 2",
            ),
            (
                "sign dismissed",
                |pc| *pc.hello.sign_fails.borrow_mut() = Some(HelloError::Cancelled),
                false,
                "Unavailable",
                "Other",
            ),
            (
                "signature refused",
                |pc| pc.hello.other_scheme.set(true),
                false,
                "Unavailable",
                "Other",
            ),
            (
                "credential replaced between create and sign",
                |pc| pc.hello.replaced_after_create.set(true),
                false,
                "Unavailable",
                "Other",
            ),
            (
                "own blob cannot be written",
                |pc| pc.block_blob(NSIS),
                false,
                "Other",
                "Other",
            ),
            (
                "the other blob cannot be deleted",
                |pc| pc.block_blob(STORE),
                true,
                "key 1",
                "Other",
            ),
        ];
        for (what, break_it, succeeds, here, there) in cases {
            let pc = Pc::new();
            pc.install(STORE).store(&[2; 32]).unwrap();
            break_it(&pc);
            let stored = pc.install(NSIS).store(&[1; 32]);
            assert_eq!(stored.is_ok(), *succeeds, "{what}");
            // `commands::keychain` tells a cancel by exactly this message.
            assert_eq!(
                stored == Err(OsKekError::Cancelled.to_string()),
                what.ends_with("dismissed"),
                "{what}"
            );
            pc.hello.create_fails.take();
            pc.hello.sign_fails.take();
            pc.hello.other_scheme.set(false);
            assert_eq!(pc.retrieve(NSIS), *here, "{what}: this install");
            assert_eq!(pc.retrieve(STORE), *there, "{what}: the other install");
        }
    }

    /// STOP 2, point 1: the two installs share the credential.
    #[test]
    fn remove_deletes_the_credential_only_without_another_blob() {
        let pc = Pc::new();
        pc.install(STORE).store(&[2; 32]).unwrap();

        // A password change in the install that does not own Hello.
        pc.install(NSIS).remove().unwrap();
        assert_eq!(pc.retrieve(STORE), "key 2");

        // The same with a leftover blob of its own.
        std::fs::write(pc.blob(NSIS), b"leftover").unwrap();
        pc.install(NSIS).remove().unwrap();
        assert!(!pc.blob(NSIS).exists());
        assert_eq!(pc.retrieve(STORE), "key 2");

        for _ in 0..2 {
            pc.install(STORE).remove().unwrap();
            assert!(!pc.blob(STORE).exists());
            assert_eq!(pc.hello.credential.get(), None);
        }
    }

    /// A check that fails is no proof that the other install has no blob.
    #[test]
    fn an_unknown_other_blob_counts_as_neither_missing_nor_ours() {
        let pc = Pc::new();
        let mut store = pc.install(NSIS);
        store.store(&[1; 32]).unwrap();
        // Every OS refuses a name with a NUL, and not with "not found".
        store.other_blob = pc.dir.path().join("a\0b");

        store.remove().unwrap();
        assert!(pc.hello.credential.get().is_some());
        assert_eq!(answer(store.retrieve()), "Other");
        assert!(!store.held_by_other_install());

        // The same when the whole data folder cannot be reached.
        std::fs::remove_dir_all(pc.dir.path()).unwrap();
        pc.install(NSIS).remove().unwrap();
        assert!(pc.hello.credential.get().is_some());
    }
}
