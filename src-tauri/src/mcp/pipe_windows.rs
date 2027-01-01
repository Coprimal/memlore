//! Windows MCP transport: a per-user named pipe
//! ([`crate::app_identity::mcp_pipe_name`]) in place of the Unix socket.
//!
//! Server side: every instance carries a protected DACL with a single ACE for
//! the current user's SID, and that SID as owner. The first instance uses
//! `FILE_FLAG_FIRST_PIPE_INSTANCE`, so an existing pipe of that name (a second
//! Memlore, or a squatter) makes the server refuse to start. Remote clients
//! are rejected.
//!
//! Client side (the `--mcp-stdio` bridge): after connecting, the process at
//! the server end must run as the current user and the pipe's owner must be
//! the current user; otherwise the bridge refuses, so a pipe squatted by
//! another user before Memlore started is never trusted. Failing to read
//! either identity is a refusal too (fail-closed).
//!
//! Every Win32 call here needs a tokio runtime only where it creates or opens
//! a tokio pipe (the reactor registers the handle).

use std::ffi::{c_void, OsStr};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr;
use std::time::Duration;

use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, PipeMode, ServerOptions,
};
use windows_sys::core::PWSTR;
use windows_sys::Win32::Foundation::{LocalFree, ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY, HANDLE};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
    CopySid, EqualSid, GetLengthSid, GetTokenInformation, IsValidSid, TokenUser,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER,
};
use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// How long the bridge waits while every server instance is busy.
const BUSY_TIMEOUT: Duration = Duration::from_secs(2);
const BUSY_RETRY_DELAY: Duration = Duration::from_millis(50);

/// Retries of the first instance while the name still exists. Our own last
/// instance from a `stop()` a moment ago can still be closing: mio closes the
/// handle only once the reactor has seen its cancelled connect complete.
const FIRST_INSTANCE_RETRIES: u32 = 10;
const FIRST_INSTANCE_RETRY_DELAY: Duration = Duration::from_millis(50);

/// Largest message a client writes. The server reads in message mode into
/// mio's 4 KiB buffers; mio 1.2.0 turns a message that does not fit
/// (`ERROR_MORE_DATA` on a read that completes at once) into a 0-byte read,
/// which would end the session as if the client had closed.
pub(crate) const MAX_MESSAGE: usize = 4096;

/// A `LocalAlloc` block from a Win32 API, freed on drop.
struct LocalBox(*mut c_void);

impl Drop for LocalBox {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the pointer came from an API documented to return a
            // `LocalAlloc` block, and it is freed exactly once.
            unsafe { LocalFree(self.0) };
        }
    }
}

/// A SID copied into memory this value owns (8-byte aligned; a SID needs 4).
pub(crate) struct OwnedSid(Vec<u64>);

impl OwnedSid {
    /// # Safety
    /// `sid` must be null or point at memory readable as a SID.
    unsafe fn copy_from(sid: PSID) -> io::Result<Self> {
        if sid.is_null() || IsValidSid(sid) == 0 {
            return Err(io::Error::other("invalid SID"));
        }
        let len = GetLengthSid(sid);
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        if CopySid(len, buf.as_mut_ptr().cast(), sid) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(buf))
    }

    fn as_psid(&self) -> PSID {
        self.0.as_ptr().cast_mut().cast()
    }

    fn equals(&self, other: &OwnedSid) -> bool {
        // SAFETY: both are valid SIDs (checked by `copy_from`); EqualSid only reads.
        unsafe { EqualSid(self.as_psid(), other.as_psid()) != 0 }
    }

    /// The string form, `S-1-5-21-…`.
    pub(crate) fn to_sid_string(&self) -> io::Result<String> {
        let mut out: PWSTR = ptr::null_mut();
        // SAFETY: valid SID; on success `out` is a NUL-terminated LocalAlloc string.
        if unsafe { ConvertSidToStringSidW(self.as_psid(), &mut out) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let _free = LocalBox(out.cast());
        // SAFETY: `out` is NUL-terminated and stays alive until `_free` drops.
        let wide = unsafe {
            let len = (0..).take_while(|&i| *out.add(i) != 0).count();
            std::slice::from_raw_parts(out, len)
        };
        Ok(String::from_utf16_lossy(wide))
    }
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// The user SID of a token (`TokenUser`).
fn token_user(token: HANDLE) -> io::Result<OwnedSid> {
    let mut len = 0u32;
    // SAFETY: size query with a null buffer; it fails and sets `len`.
    unsafe { GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut len) };
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buf` holds at least `len` bytes, aligned for TOKEN_USER.
    if unsafe { GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: on success the buffer starts with a TOKEN_USER whose SID points
    // inside the buffer, which is alive for the copy.
    unsafe { OwnedSid::copy_from((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid) }
}

/// The user SID of a process's primary token.
fn process_user(process: HANDLE) -> io::Result<OwnedSid> {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: `process` is a valid process handle; `token` receives a new handle.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `token` is a fresh handle owned (and closed) only here.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    token_user(token.as_raw_handle())
}

/// The SID of the user this process runs as.
pub(crate) fn current_user() -> io::Result<OwnedSid> {
    // SAFETY: the current-process pseudo-handle needs no closing.
    process_user(unsafe { GetCurrentProcess() })
}

/// This user's pipe for this build's identifier; `None` when the user's SID
/// cannot be read (the server then reports MCP as unsupported, the bridge
/// refuses).
pub(crate) fn default_pipe_name() -> Option<PathBuf> {
    let sid = current_user().ok()?.to_sid_string().ok()?;
    Some(PathBuf::from(crate::app_identity::mcp_pipe_name(
        crate::app_identity::APP_IDENTIFIER,
        &sid,
    )))
}

/// One server instance of `name`: owner and only ACE = the current user
/// (`P`: the DACL inherits nothing), remote clients rejected. With `first`,
/// creation fails if any pipe of that name exists.
///
/// Message type, so the bridge's zero-length write (its end of stdin; a
/// pipe has no half-close) reaches the server as EOF: a byte-type pipe drops
/// zero-length writes. Clients still read in byte mode, so the server's
/// replies arrive as one byte stream. Must run inside a tokio runtime.
pub(crate) fn create_instance(name: &Path, first: bool) -> io::Result<NamedPipeServer> {
    let sid = current_user()?.to_sid_string()?;
    let sddl = wide(OsStr::new(&format!("O:{sid}D:P(A;;GA;;;{sid})")));
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `sddl` is NUL-terminated; on success `descriptor` is a LocalAlloc block.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let _free = LocalBox(descriptor);
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let mut options = ServerOptions::new();
    options
        .first_pipe_instance(first)
        .reject_remote_clients(true)
        .pipe_mode(PipeMode::Message);
    // SAFETY: `attributes` is a valid SECURITY_ATTRIBUTES whose descriptor
    // outlives the call (CreateNamedPipeW copies it into the pipe).
    unsafe {
        options.create_with_security_attributes_raw(
            name,
            (&mut attributes as *mut SECURITY_ATTRIBUTES).cast(),
        )
    }
}

/// The first instance of `name`, retried briefly while the name still
/// exists (see [`FIRST_INSTANCE_RETRIES`]). An error for which
/// [`is_name_taken`] is true means another server holds the name.
pub(crate) async fn create_first_instance(name: &Path) -> io::Result<NamedPipeServer> {
    let mut attempt = 0;
    loop {
        match create_instance(name, true) {
            Err(e) if is_name_taken(&e) && attempt < FIRST_INSTANCE_RETRIES => {
                attempt += 1;
                tokio::time::sleep(FIRST_INSTANCE_RETRY_DELAY).await;
            }
            other => return other,
        }
    }
}

/// `FILE_FLAG_FIRST_PIPE_INSTANCE` fails with `ERROR_ACCESS_DENIED` when a
/// pipe of that name exists; `ERROR_PIPE_BUSY` when its instances are all
/// used. Both mean the name is taken.
pub(crate) fn is_name_taken(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(code) if code == ERROR_ACCESS_DENIED as i32 || code == ERROR_PIPE_BUSY as i32
    )
}

/// Why the bridge got no trusted connection.
#[derive(Debug)]
pub(crate) enum ClientError {
    /// No pipe, or every instance stayed busy: Memlore is not serving.
    Unavailable,
    /// The pipe is served or owned by another user.
    Untrusted(String),
}

/// Opens `name` and checks who serves it ([`verify_server`]) before a single
/// byte is exchanged. Must run inside a tokio runtime.
pub(crate) async fn connect_verified(name: &Path) -> Result<NamedPipeClient, ClientError> {
    let deadline = tokio::time::Instant::now() + BUSY_TIMEOUT;
    let client = loop {
        // ClientOptions defaults to SECURITY_SQOS_PRESENT |
        // SECURITY_IDENTIFICATION: the server may identify this client but
        // never impersonate it.
        match ClientOptions::new().open(name) {
            Ok(client) => break client,
            Err(e)
                if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(BUSY_RETRY_DELAY).await;
            }
            Err(_) => return Err(ClientError::Unavailable),
        }
    };
    verify_server(client.as_raw_handle()).map_err(ClientError::Untrusted)?;
    Ok(client)
}

/// Client-side check of a connected pipe: the server process's token user
/// and the pipe's owner must both be the current user. Any failure to read
/// them is an error (fail-closed).
pub(crate) fn verify_server(pipe: HANDLE) -> Result<(), String> {
    let current = current_user().map_err(|e| format!("cannot read the current user: {e}"))?;
    let server = server_process_user(pipe)
        .map_err(|e| format!("cannot read the pipe server's user: {e}"))?;
    let owner = pipe_owner(pipe).map_err(|e| format!("cannot read the pipe's owner: {e}"))?;
    check_identity(&current, &server, &owner)
}

/// The comparison behind [`verify_server`], separate so tests can feed it
/// another identity.
pub(crate) fn check_identity(
    current: &OwnedSid,
    server_user: &OwnedSid,
    owner: &OwnedSid,
) -> Result<(), String> {
    if !server_user.equals(current) {
        return Err("the MCP pipe is served by a process of another user".into());
    }
    if !owner.equals(current) {
        return Err("the MCP pipe is owned by another user".into());
    }
    Ok(())
}

/// GetNamedPipeServerProcessId → OpenProcess → OpenProcessToken → TokenUser.
fn server_process_user(pipe: HANDLE) -> io::Result<OwnedSid> {
    let mut pid = 0u32;
    // SAFETY: `pipe` is a connected client handle; `pid` is a valid out pointer.
    if unsafe { GetNamedPipeServerProcessId(pipe, &mut pid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: plain call; a null result is checked below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `process` is a fresh handle owned (and closed) only here.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    process_user(process.as_raw_handle())
}

/// The owner SID of the pipe object behind `pipe` (GetSecurityInfo).
fn pipe_owner(pipe: HANDLE) -> io::Result<OwnedSid> {
    let mut owner: PSID = ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: valid handle opened with READ_CONTROL (GENERIC_READ); the out
    // pointers are valid; `descriptor` is a LocalAlloc block `owner` points into.
    let status = unsafe {
        GetSecurityInfo(
            pipe,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    let _free = LocalBox(descriptor);
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    // SAFETY: `owner` is null or points into `descriptor`, alive until `_free`.
    unsafe { OwnedSid::copy_from(owner) }
}

/// A unique pipe name per test, so parallel tests never collide.
#[cfg(test)]
pub(crate) fn test_pipe_name() -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    PathBuf::from(format!(
        r"\\.\pipe\memlore-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Whether a pipe of that name exists, without connecting to it (opening the
/// name, as `Path::exists` does, would take a server instance).
#[cfg(test)]
pub(crate) fn pipe_exists(name: &Path) -> bool {
    use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows_sys::Win32::System::Pipes::WaitNamedPipeW;
    let name = wide(name.as_os_str());
    // SAFETY: NUL-terminated name. TRUE: an instance is free. FALSE with
    // ERROR_FILE_NOT_FOUND: no pipe; any other error (timeout): all busy.
    if unsafe { WaitNamedPipeW(name.as_ptr(), 1) } != 0 {
        return true;
    }
    io::Error::last_os_error().raw_os_error() != Some(ERROR_FILE_NOT_FOUND as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
    use windows_sys::Win32::Security::{
        AclSizeInformation, GetAce, GetAclInformation, ACCESS_ALLOWED_ACE, ACL,
        ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION,
    };

    /// `ACCESS_ALLOWED_ACE_TYPE` (winnt.h).
    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;

    fn sid_from_string(s: &str) -> OwnedSid {
        let s = wide(OsStr::new(s));
        let mut sid: PSID = ptr::null_mut();
        // SAFETY: NUL-terminated string; `sid` is a LocalAlloc block on success.
        assert_ne!(unsafe { ConvertStringSidToSidW(s.as_ptr(), &mut sid) }, 0);
        let _free = LocalBox(sid);
        // SAFETY: valid SID, alive until `_free`.
        unsafe { OwnedSid::copy_from(sid) }.expect("copy SID")
    }

    #[tokio::test]
    async fn pipe_dacl_is_owner_only() {
        let name = test_pipe_name();
        let server = create_instance(&name, true).expect("create pipe");
        let current = current_user().expect("current user");

        let mut owner: PSID = ptr::null_mut();
        let mut dacl: *mut ACL = ptr::null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
        // SAFETY: valid server handle and out pointers.
        let status = unsafe {
            GetSecurityInfo(
                server.as_raw_handle(),
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                ptr::null_mut(),
                &mut dacl,
                ptr::null_mut(),
                &mut descriptor,
            )
        };
        let _free = LocalBox(descriptor);
        assert_eq!(status, 0, "GetSecurityInfo failed");
        // SAFETY: `owner` points into `descriptor`.
        let owner = unsafe { OwnedSid::copy_from(owner) }.expect("owner SID");
        assert!(
            owner.equals(&current),
            "the pipe owner must be the current user"
        );

        assert!(!dacl.is_null(), "a null DACL would grant everyone access");
        let mut info = ACL_SIZE_INFORMATION {
            AceCount: 0,
            AclBytesInUse: 0,
            AclBytesFree: 0,
        };
        // SAFETY: `dacl` points into `descriptor`; `info` matches the class.
        assert_ne!(
            unsafe {
                GetAclInformation(
                    dacl,
                    (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
                    std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                    AclSizeInformation,
                )
            },
            0
        );
        assert_eq!(info.AceCount, 1, "the DACL must hold exactly one ACE");

        let mut ace: *mut c_void = ptr::null_mut();
        // SAFETY: index 0 exists (AceCount == 1).
        assert_ne!(unsafe { GetAce(dacl, 0, &mut ace) }, 0);
        let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
        // SAFETY: `ace` points at an ACE inside the DACL; an allow ACE's SID
        // starts at `SidStart`.
        let (ace_type, ace_sid) = unsafe {
            (
                (*ace).Header.AceType,
                OwnedSid::copy_from(ptr::addr_of_mut!((*ace).SidStart).cast()),
            )
        };
        assert_eq!(ace_type, ACCESS_ALLOWED_ACE_TYPE, "the one ACE must allow");
        assert!(
            ace_sid.expect("ACE SID").equals(&current),
            "the one ACE must be for the current user"
        );
        drop(server);
    }

    #[tokio::test]
    async fn bridge_check_accepts_a_pipe_this_user_serves() {
        let name = test_pipe_name();
        let _server = create_instance(&name, true).expect("create pipe");
        let client = ClientOptions::new().open(&name).expect("open pipe");
        assert_eq!(verify_server(client.as_raw_handle()), Ok(()));
    }

    /// A pipe created by another identity: the server process's user or the
    /// pipe's owner differs from the current user. A test cannot create a pipe
    /// as another user, so the comparison is fed a made-up user SID.
    #[test]
    fn bridge_check_refuses_a_pipe_of_another_identity() {
        let current = current_user().expect("current user");
        let other = sid_from_string("S-1-5-21-1111111111-2222222222-3333333333-1001");
        assert!(!other.equals(&current), "the made-up SID must not be ours");

        let err = check_identity(&current, &other, &current).expect_err("foreign server");
        assert!(err.contains("another user"), "got {err}");
        let err = check_identity(&current, &current, &other).expect_err("foreign owner");
        assert!(err.contains("another user"), "got {err}");
        assert_eq!(check_identity(&current, &current, &current), Ok(()));
    }

    #[tokio::test]
    async fn second_first_instance_of_a_name_is_refused() {
        let name = test_pipe_name();
        let _first = create_instance(&name, true).expect("create pipe");
        let err = create_instance(&name, true).expect_err("the name is taken");
        assert!(is_name_taken(&err), "got {err:?}");
    }
}
