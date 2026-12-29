//! Windows Hello probe: what `KeyCredentialManager` really does on a machine.
//! Built and copied to the Windows VM by
//! `bash scripts/windows/vm.sh example hello_probe --arch arm64`.
//!
//!   hello_probe           create a throwaway credential, sign one challenge
//!                         twice, check both, delete the credential
//!   hello_probe create    create the credential, keep it, and wrap a test key
//!                         under it in `Downloads\hello_probe.blob`
//!   hello_probe sign      unwrap that blob, also from another install context
//!                         (dismiss the prompt to see how a cancel is reported)
//!   hello_probe delete    delete the credential and the blob
//!
//! Prints to stdout and appends to `Downloads\hello_probe.log`. It never prints
//! a signature: on a real credential that is key material.

#[cfg(windows)]
fn main() {
    probe::main();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("hello_probe runs on Windows only");
}

#[cfg(windows)]
mod probe {
    use std::io::Write;
    use std::sync::mpsc::{channel, RecvTimeoutError};
    use std::time::Duration;

    use app_lib::commands::hello_kek::{self, HelloBlobError, HelloSignature};
    use app_lib::windows::hello::{self, HelloError, SignedChallenge};
    use app_lib::windows::package;
    use rsa::pkcs8::DecodePublicKey;
    use rsa::traits::PublicKeyParts;
    use windows::core::HSTRING;
    use windows::Security::Credentials::KeyCredentialManager;
    use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow};

    /// Never the app's own credential name.
    const NAME: &str = "app.memlore.hello-probe";
    const BLOB: &str = "hello_probe.blob";
    const TEST_KEK: [u8; 32] = [7; 32];

    pub fn main() {
        let mode = std::env::args().nth(1).unwrap_or_default();
        say(&format!(
            "== hello_probe {mode} packaged={} family={}",
            package::is_packaged(),
            package::package_family_name().unwrap_or_else(|| "none".into())
        ));
        say(&format!("supported: {:?}", hello::is_supported()));
        let result = match mode.as_str() {
            "" => full_run(),
            "create" => create_and_seal(),
            "sign" => open_kept_blob(),
            "delete" => {
                let result = hello::delete(NAME);
                let _ = std::fs::remove_file(downloads().join(BLOB));
                say(&format!("delete: {result:?}"));
                result
            }
            _ => Err(HelloError::Other(format!("unknown mode {mode}"))),
        };
        if let Err(e) = result {
            say(&format!("FAILED: {e:?}"));
            std::process::exit(1);
        }
    }

    fn full_run() -> Result<(), HelloError> {
        // Leftover of an aborted run.
        hello::delete(NAME)?;
        let missing = hello::sign(NAME, b"x").err();
        say(&format!("sign without a credential: {missing:?}"));

        prompt("create", || hello::create_if_missing(NAME))?;
        let result = check_signatures();
        let deleted = hello::delete(NAME);
        say(&format!("delete: {deleted:?}"));
        let missing = hello::sign(NAME, b"x").err();
        say(&format!("sign after the delete: {missing:?}"));
        result.and(deleted)
    }

    fn check_signatures() -> Result<(), HelloError> {
        say(&format!("attestation: {}", attestation()));
        let salt = hello_kek::new_salt();
        let challenge = hello_kek::challenge(&salt);
        let first = prompt("sign 1", || hello::sign(NAME, &challenge))?;
        let second = prompt("sign 2", || hello::sign(NAME, &challenge))?;

        describe(&first, &challenge);
        let deterministic = *first.signature == *second.signature;
        let gate = |s: SignedChallenge| HelloSignature::accept(&s.public_key, &salt, s.signature);
        let (first, second) = (gate(first), gate(second));
        say(&format!(
            "deterministic={deterministic} pkcs1v15={}",
            first.is_ok() && second.is_ok()
        ));
        let (first, second) = (first.map_err(other)?, second.map_err(other)?);

        // What unlock does: wrap under one signature, unwrap under the next.
        let blob = hello_kek::seal(&TEST_KEK, &first, NAME);
        let opened = hello_kek::open(&blob, &second, NAME).map_err(other)?;
        say(&format!("blob round trip: {}", *opened == TEST_KEK));
        Ok(())
    }

    fn create_and_seal() -> Result<(), HelloError> {
        prompt("create", || hello::create_if_missing(NAME))?;
        let signature = sign_and_accept(&hello_kek::new_salt())?;
        let blob = hello_kek::seal(&TEST_KEK, &signature, NAME);
        std::fs::write(downloads().join(BLOB), blob).map_err(|e| HelloError::Other(e.to_string()))
    }

    fn open_kept_blob() -> Result<(), HelloError> {
        let blob = std::fs::read(downloads().join(BLOB)).unwrap_or_default();
        // Without a blob the credential is still tried, on a new challenge.
        let salt = hello_kek::blob_salt(&blob).unwrap_or_else(|_| hello_kek::new_salt());
        let signature = sign_and_accept(&salt)?;
        let opened = hello_kek::open(&blob, &signature, NAME).map(|kek| *kek == TEST_KEK);
        say(&format!("kept blob opens: {opened:?}"));
        Ok(())
    }

    fn sign_and_accept(salt: &[u8; hello_kek::SALT_LEN]) -> Result<HelloSignature, HelloError> {
        let signed = prompt("sign", || hello::sign(NAME, &hello_kek::challenge(salt)))?;
        say(&format!(
            "public key SHA-256: {}",
            hex::encode(<rsa::sha2::Sha256 as rsa::sha2::Digest>::digest(
                &signed.public_key
            ))
        ));
        HelloSignature::accept(&signed.public_key, salt, signed.signature).map_err(other)
    }

    fn other(e: HelloBlobError) -> HelloError {
        HelloError::Other(format!("{e:?}"))
    }

    /// The key's algorithm, and which part of PKCS#1 v1.5 Windows does itself.
    fn describe(signed: &SignedChallenge, challenge: &[u8; 32]) {
        let Ok(key) = rsa::PublicKey::from_public_key_der(&signed.public_key) else {
            say(&format!(
                "algorithm: not RSA, {}-byte public key {}",
                signed.public_key.len(),
                hex::encode(&signed.public_key)
            ));
            return;
        };
        let hashed = key.pkcs1v15_verify::<rsa::sha2::Sha256>(challenge, &signed.signature);
        let as_is = key.pkcs1v15_verify_prehash::<rsa::sha2::Sha256>(challenge, &signed.signature);
        say(&format!(
            "algorithm: RSA-{}, signature {} bytes, challenge hashed by Windows={} signed as is={}",
            key.size() * 8,
            signed.signature.len(),
            hashed.is_ok(),
            as_is.is_ok()
        ));
    }

    /// 0 = attested by a TPM, 2 = not supported (e.g. a software key).
    fn attestation() -> String {
        let status = || -> windows::core::Result<i32> {
            let opened = KeyCredentialManager::OpenAsync(&HSTRING::from(NAME))?.get()?;
            let result = opened.Credential()?.GetAttestationAsync()?.get()?;
            Ok(result.Status()?.0)
        };
        match status() {
            Ok(code) => format!("status {code}"),
            Err(e) => format!("error {e}"),
        }
    }

    /// Runs a prompting call and logs which window is in front meanwhile.
    fn prompt<T>(
        what: &str,
        call: impl FnOnce() -> Result<T, HelloError>,
    ) -> Result<T, HelloError> {
        let result = std::thread::scope(|scope| {
            let (_running, over) = channel::<()>();
            scope.spawn(move || {
                let mut last = String::new();
                loop {
                    let now = foreground();
                    if now != last {
                        say(&format!("  in front: {now}"));
                        last = now;
                    }
                    if over.recv_timeout(Duration::from_millis(50))
                        != Err(RecvTimeoutError::Timeout)
                    {
                        break;
                    }
                }
            });
            call()
        });
        match &result {
            Ok(_) => say(&format!("{what}: ok")),
            Err(e) => say(&format!("{what}: {e:?}")),
        }
        result
    }

    /// The window class only: a title can hold private text.
    fn foreground() -> String {
        let mut class = [0u16; 128];
        // SAFETY: plain window calls; a null window gives an empty string.
        let len = unsafe { GetClassNameW(GetForegroundWindow(), &mut class) };
        format!(
            "[{}]",
            String::from_utf16_lossy(&class[..len.max(0) as usize])
        )
    }

    fn downloads() -> std::path::PathBuf {
        let home = std::env::var_os("USERPROFILE").unwrap_or_default();
        std::path::Path::new(&home).join("Downloads")
    }

    fn say(line: &str) {
        println!("{line}");
        let log = downloads().join("hello_probe.log");
        if let Ok(mut file) = std::fs::File::options().create(true).append(true).open(log) {
            let _ = writeln!(file, "{line}");
        }
    }
}
