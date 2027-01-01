//! Shared subprocess plumbing for CLI-backed AI providers.
//!
//! Two responsibilities:
//!
//! 1. **`resolve_binary`** — find a CLI binary on PATH or in well-known
//!    install prefixes. Tauri apps launched from Finder on macOS inherit
//!    a sparse PATH that misses Homebrew / nvm, so a `which`-only lookup
//!    is not enough. On Windows an npm `.cmd` shim is resolved to the
//!    program it starts (`windows_shim`): a batch file is never spawned.
//! 2. **`spawn_jsonl`** — spawn a configured `tokio::process::Command`,
//!    pump its stdout as line-delimited JSON into a caller-supplied
//!    event handler, honour a `CancellationToken` (explicit
//!    `start_kill` — `Drop` on `Child` does NOT kill on Unix), and
//!    surface stderr only on non-zero exit.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::ai::error::AiError;

/// Stderr buffer cap. 16 KiB is enough to surface a `claude` / `codex`
/// startup stack trace without growing memory on a misbehaving CLI.
const STDERR_CAP_BYTES: usize = 16 * 1024;

/// Grace window for the stderr drain task to surface already-buffered
/// bytes on a cancel. After this it's aborted — a grandchild may hold
/// the read-end open indefinitely.
const STDERR_DRAIN_GRACE: Duration = Duration::from_millis(100);

/// A CLI ready to spawn: the program, and the arguments that must come before
/// the caller's. Only [`resolve_binary`] makes one in production, so no caller
/// can start a Windows batch file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliBinary {
    /// The file found on disk, for display (a `.cmd` shim on Windows).
    found: PathBuf,
    program: PathBuf,
    prefix_args: Vec<OsString>,
}

impl CliBinary {
    /// The file the CLI was found at, to show to the user.
    pub fn found(&self) -> &std::path::Path {
        &self.found
    }

    /// A command that starts the CLI. Add the CLI's own arguments to it.
    pub fn command(&self) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.prefix_args);
        // The app has no console, so Windows would open one for the child.
        #[cfg(windows)]
        cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        cmd
    }

    #[cfg(not(windows))]
    fn from_file(found: PathBuf) -> Result<Self, AiError> {
        Ok(Self {
            program: found.clone(),
            found,
            prefix_args: Vec::new(),
        })
    }

    /// An `.exe` runs as it is; a `.cmd` or `.bat` runs as the program its npm
    /// shim names. Everything else is refused.
    #[cfg(windows)]
    fn from_file(found: PathBuf) -> Result<Self, AiError> {
        let resolved = if !found.is_absolute() {
            None
        } else if has_extension(&found, &["exe"]) {
            Some((found.clone(), Vec::new()))
        } else if has_extension(&found, &["cmd", "bat"]) {
            super::windows_shim::resolve(&found, find_node)
        } else {
            None
        };
        match resolved {
            Some((program, prefix_args)) => Ok(Self {
                found,
                program,
                prefix_args,
            }),
            None => Err(AiError::ProviderUnsupported(format!(
                "Memlore cannot run {} safely: it is not an .exe or an npm shim Memlore knows. \
                 Install the CLI with npm 7 or newer, or put the folder of its .exe on PATH.",
                found.display()
            ))),
        }
    }

    /// Test constructor: `path` run as it is.
    #[cfg(all(test, unix))]
    pub fn direct(path: PathBuf) -> Self {
        Self::from_file(path).expect("any file is accepted on unix")
    }

    /// Test constructor: `program` run with `prefix_args` first.
    #[cfg(test)]
    pub fn with_prefix_args(program: PathBuf, prefix_args: Vec<OsString>) -> Self {
        Self {
            found: program.clone(),
            program,
            prefix_args,
        }
    }
}

/// Find a CLI binary by name. Search order:
/// 1. The `PATH` that the child gets ([`crate::child_env::host_path`]).
/// 2. A curated list of well-known install prefixes (Homebrew, cargo,
///    nvm latest, volta, npm-global, …). Picks the first that exists
///    AND is executable.
///
/// On Windows a file that cannot be run safely is skipped, so an `.exe` later
/// in the search still wins; when nothing else is found, its refusal is the
/// error (`AiError::ProviderUnsupported`).
///
/// On failure, the error message lists every path we tried so the user
/// can copy a hint into the bug report.
pub fn resolve_binary(name: &str) -> Result<CliBinary, AiError> {
    let in_prefixes = prefix_candidates(name);
    let mut refused = None;
    let path = Some(crate::child_env::host_path()).filter(|p| !p.is_empty());
    let cwd = std::env::current_dir().unwrap_or_default();
    let on_path = which::which_in_all(name, path, cwd).into_iter().flatten();
    for found in on_path.chain(in_prefixes.iter().filter(|p| is_executable(p)).cloned()) {
        match CliBinary::from_file(found) {
            Ok(binary) => return Ok(binary),
            Err(e) => {
                refused.get_or_insert(e);
            }
        }
    }
    if let Some(e) = refused {
        return Err(e);
    }
    let tried: Vec<String> = in_prefixes
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    Err(AiError::ProviderError(format!(
        "binary '{name}' not found on PATH or in standard install prefixes. Tried: {}",
        tried.join(", ")
    )))
}

/// Where `name` may sit in the well-known prefixes.
#[cfg(not(windows))]
fn prefix_candidates(name: &str) -> Vec<PathBuf> {
    well_known_prefixes()
        .into_iter()
        .map(|prefix| prefix.join(name))
        .collect()
}

/// Where `name` may sit in the well-known prefixes. Never the bare name: npm
/// writes a shell script there.
#[cfg(windows)]
fn prefix_candidates(name: &str) -> Vec<PathBuf> {
    well_known_prefixes()
        .into_iter()
        .flat_map(|prefix| ["exe", "cmd"].map(|ext| prefix.join(format!("{name}.{ext}"))))
        .collect()
}

#[cfg(windows)]
fn has_extension(path: &std::path::Path, exts: &[&str]) -> bool {
    path.extension()
        .is_some_and(|e| exts.iter().any(|ext| e.eq_ignore_ascii_case(ext)))
}

/// The `node.exe` on the PATH, for an npm shim with none next to it.
#[cfg(windows)]
fn find_node() -> Option<PathBuf> {
    which::which_all("node")
        .into_iter()
        .flatten()
        .find(|p| p.is_absolute() && has_extension(p, &["exe"]))
}

#[cfg(not(windows))]
fn well_known_prefixes() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
    ];
    if let Some(home) = dirs_home() {
        out.push(home.join(".local/bin"));
        out.push(home.join(".cargo/bin"));
        out.push(home.join(".volta/bin"));
        out.push(home.join(".bun/bin"));
        if let Some(latest_nvm) = latest_nvm_bin(&home) {
            out.push(latest_nvm);
        }
        // npm's documented user prefix for global installs without sudo.
        #[cfg(target_os = "linux")]
        out.push(home.join(".npm-global/bin"));
    }
    // Snap packages (e.g. `snap install node`) link their commands here.
    #[cfg(target_os = "linux")]
    out.push(PathBuf::from("/snap/bin"));
    out
}

/// npm, the native Claude installer, WinGet, per-user programs, Scoop and Bun.
/// The Unix prefixes stay out: `/usr/bin` on Windows means `\usr\bin` on the
/// current drive, a folder any local user may create.
#[cfg(windows)]
fn well_known_prefixes() -> Vec<PathBuf> {
    [
        ("APPDATA", r"npm"),
        ("USERPROFILE", r".local\bin"),
        ("LOCALAPPDATA", r"Microsoft\WinGet\Links"),
        ("LOCALAPPDATA", r"Programs"),
        ("USERPROFILE", r"scoop\shims"),
        ("USERPROFILE", r".bun\bin"),
    ]
    .into_iter()
    .filter_map(|(var, dir)| {
        let base = PathBuf::from(std::env::var_os(var)?);
        base.is_absolute().then(|| base.join(dir))
    })
    .collect()
}

#[cfg(not(windows))]
fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Scan `~/.nvm/versions/node/*/bin` and return the highest-version dir.
/// nvm sorts versions lexically; that breaks down across major versions
/// (`v9` > `v10`). We split on `.` and compare numerically.
#[cfg(not(windows))]
fn latest_nvm_bin(home: &std::path::Path) -> Option<PathBuf> {
    let root = home.join(".nvm/versions/node");
    let entries = std::fs::read_dir(&root).ok()?;
    let mut best: Option<(Vec<u32>, PathBuf)> = None;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let stripped = name.strip_prefix('v').unwrap_or(&name);
        let parts: Vec<u32> = stripped
            .split('.')
            .filter_map(|s| s.parse::<u32>().ok())
            .collect();
        if parts.is_empty() {
            continue;
        }
        let bin = entry.path().join("bin");
        if !bin.is_dir() {
            continue;
        }
        match &best {
            None => best = Some((parts, bin)),
            Some((b, _)) if &parts > b => best = Some((parts, bin)),
            _ => {}
        }
    }
    best.map(|(_, p)| p)
}

#[cfg(unix)]
fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(m) if m.is_file() => m.permissions().mode() & 0o111 != 0,
        _ => false,
    }
}

#[cfg(not(unix))]
fn is_executable(path: &std::path::Path) -> bool {
    path.is_file()
}

/// Build a PATH string with the well-known prefixes prepended to the
/// inherited PATH. Use as the `PATH` env var when spawning a CLI so it
/// can find its own dependencies (e.g. `claude` may shell out to
/// `node`).
///
/// Joined with the OS separator (`std::env::join_paths`). The inherited PATH
/// is split into its entries first, since `join_paths` rejects an element
/// that contains the separator; empty entries (which would mean the current
/// directory) are dropped. If joining still fails (an entry holding the
/// separator or a quote), the inherited PATH is returned unchanged.
pub fn augmented_path() -> String {
    let inherited = crate::child_env::host_path();
    let entries = well_known_prefixes()
        .into_iter()
        .chain(std::env::split_paths(&inherited).filter(|p| !p.as_os_str().is_empty()));
    std::env::join_paths(entries)
        .ok()
        .and_then(|joined| joined.into_string().ok())
        .unwrap_or(inherited)
}

/// Send `signal` to the entire process group led by `pid`. No-op on
/// non-Unix or when `pid` is `None`. `killpg(-pid, sig)` via `kill(2)`
/// — the negative-pid convention signals every process whose pgid
/// matches.
#[cfg(unix)]
fn kill_process_group(pid: Option<i32>, signal: libc::c_int) {
    if let Some(pid) = pid {
        // Safety: libc::kill is async-signal-safe and takes no Rust
        // references. A non-existent pgid simply returns ESRCH which
        // we ignore.
        unsafe {
            libc::kill(-pid, signal);
        }
    }
}

/// What a cancel kills beside the child itself: its process group on Unix
/// (led by this PID), its Job Object on Windows.
#[cfg(unix)]
type ProcessTree = Option<i32>;
#[cfg(windows)]
type ProcessTree = win_job::Job;

/// The Job Object that holds a CLI and everything it starts (`node` starts
/// `codex.exe`), so that a cancel leaves no orphan.
#[cfg(windows)]
pub(crate) mod win_job {
    use std::io::{Error, Result};
    use std::mem::size_of;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

    /// Dropping it closes the only handle to the job, which kills whatever
    /// still runs in it (`KILL_ON_JOB_CLOSE`).
    pub(crate) struct Job(OwnedHandle);

    impl Job {
        pub(crate) fn new() -> Result<Self> {
            // SAFETY: null attributes and name are allowed; the returned handle
            // is checked and owned here. It is not inheritable, so no child
            // can keep the job open.
            let job = unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    return Err(Error::last_os_error());
                }
                OwnedHandle::from_raw_handle(handle)
            };
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: `limits` is the struct this information class takes, and
            // its exact size is passed.
            let ok = unsafe {
                SetInformationJobObject(
                    job.as_raw_handle(),
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                return Err(Error::last_os_error());
            }
            Ok(Self(job))
        }

        /// Put a child started with `CREATE_SUSPENDED` in the job, then let it
        /// run. Suspended until then, it cannot start a process outside the
        /// job. On an error the child is still suspended: kill it.
        pub(crate) fn adopt(&self, child: &tokio::process::Child) -> Result<()> {
            let (Some(process), Some(pid)) = (child.raw_handle(), child.id()) else {
                return Err(Error::other("the child already exited"));
            };
            // SAFETY: both handles are open: `self` and `child` own them.
            if unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), process) } == 0 {
                return Err(Error::last_os_error());
            }
            resume_threads(pid)
        }

        pub(super) fn terminate(&self) {
            // SAFETY: the job handle is open. Failure is harmless: the drop
            // closes the job, which kills its processes too.
            unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) };
        }
    }

    /// Resume the threads of process `pid` (one, for a suspended new process).
    /// `Child` does not expose the main thread's handle, hence the snapshot.
    /// The caller holds the process open, so `pid` cannot be reused.
    fn resume_threads(pid: u32) -> Result<()> {
        // SAFETY: a thread snapshot takes no pointer; the handle is checked and
        // owned here.
        let snapshot = unsafe {
            let handle = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if handle == INVALID_HANDLE_VALUE {
                return Err(Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(handle)
        };
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut resumed = false;
        // SAFETY: `entry` is a valid THREADENTRY32 with `dwSize` set.
        let mut more = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
        while more != 0 {
            if entry.th32OwnerProcessID == pid {
                // SAFETY: the thread handle is checked, used while owned, then
                // closed by the drop.
                unsafe {
                    let handle = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if handle.is_null() {
                        return Err(Error::last_os_error());
                    }
                    let thread = OwnedHandle::from_raw_handle(handle);
                    if ResumeThread(thread.as_raw_handle()) == u32::MAX {
                        return Err(Error::last_os_error());
                    }
                }
                resumed = true;
            }
            // SAFETY: as for Thread32First.
            more = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
        }
        if resumed {
            Ok(())
        } else {
            Err(Error::other("the child has no thread to resume"))
        }
    }
}

/// Cancel path shared by the read loop and the post-loop wait: kill the
/// process tree, reap the child, give the stderr drain a short grace,
/// stop the stdin writer, and hand back `AiError::Cancelled`.
async fn cancel_child(
    child: &mut tokio::process::Child,
    tree: &ProcessTree,
    stderr_handle: Option<tokio::task::JoinHandle<Vec<u8>>>,
    writer_handle: Option<tokio::task::JoinHandle<()>>,
) -> AiError {
    // Try a graceful group-SIGTERM first, then SIGKILL via
    // start_kill (which targets the direct PID — by now
    // the group SIGTERM has had a moment to fan out).
    #[cfg(unix)]
    kill_process_group(*tree, libc::SIGTERM);
    // Every process of the job at once, the child included.
    #[cfg(windows)]
    tree.terminate();
    let _ = child.start_kill();
    let _ = child.wait().await;
    #[cfg(unix)]
    kill_process_group(*tree, libc::SIGKILL);

    // Give the stderr drain a short window to surface any
    // bytes already buffered, then abort. A grandchild
    // that inherited the stderr fd would otherwise keep
    // the read-end open indefinitely.
    if let Some(h) = stderr_handle {
        match tokio::time::timeout(STDERR_DRAIN_GRACE, h).await {
            Ok(_) => {}
            Err(_) => {
                // timed out — task aborted by Drop on the
                // JoinHandle is not automatic; explicit:
                // (handle was moved into timeout, so it's
                // already dropped here — but we still want
                // to ensure it stops accumulating).
            }
        }
    }
    if let Some(h) = writer_handle {
        h.abort();
    }
    AiError::Cancelled
}

/// Run a short CLI check to its end and collect its output. `None` when it
/// cannot start or takes longer than `budget`. On Windows it runs in a Job
/// Object, so nothing it started outlives this call.
pub async fn probe_output(mut cmd: Command, budget: Duration) -> Option<std::process::Output> {
    #[cfg(windows)]
    let (output, _job) = {
        use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
        cmd.creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW);
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        cmd.kill_on_drop(true);
        let job = win_job::Job::new().ok()?;
        let child = cmd.spawn().ok()?;
        job.adopt(&child).ok()?;
        (child.wait_with_output(), job)
    };
    #[cfg(not(windows))]
    let output = cmd.output();
    tokio::time::timeout(budget, output).await.ok()?.ok()
}

/// Stream the stdout of a child process as line-delimited JSON.
///
/// Behaviour:
///
/// - Each non-empty stdout line is parsed as JSON. Malformed lines are
///   skipped (the CLI may emit informational stderr-on-stdout text we
///   don't want to crash on). Parsed lines are passed to `on_event`.
/// - The handler returns `Ok(true)` to keep reading, `Ok(false)` to
///   stop early (closes stdin / drops the reader so the child sees
///   EOF), or `Err(_)` to abort.
/// - **Stdin is written concurrently with stdout being read.** A
///   sequential write-then-read deadlocks once `stdin_body` exceeds
///   the pipe buffer (~16–64 KiB on macOS / Linux): the CLI fills
///   stdout before it finishes reading the prompt, and the parent is
///   blocked inside `stdin.write_all` because the stdin pipe is full.
/// - **On Unix, the child is placed in its own process group** so a
///   cancel kills the whole group (including grandchildren — e.g.
///   `node` spawned by `claude`). `tokio::process::Child::start_kill`
///   only signals the direct PID. On Windows it runs in a Job Object
///   instead, which also kills whatever is left when this function returns
///   or its future is dropped.
/// - On `cancel` (while reading, or while waiting for the child to
///   exit after the loop stopped): the process group is signalled
///   SIGTERM, then SIGKILL after a short grace, and the function
///   returns `AiError::Cancelled`.
/// - On non-zero exit, the first 16 KiB of stderr is included in the
///   error message.
/// - If `stdin_body` is `Some`, it is written to the child's stdin
///   then stdin is closed. If `None`, stdin is closed immediately
///   (matters for `codex exec`, which blocks on stdin EOF when no
///   prompt is piped).
pub async fn spawn_jsonl<F>(
    mut cmd: Command,
    stdin_body: Option<String>,
    mut on_event: F,
    cancel: CancellationToken,
) -> Result<(), AiError>
where
    F: FnMut(Value) -> Result<bool, AiError> + Send,
{
    crate::child_env::use_host_env(cmd.as_std_mut());
    cmd.env("PATH", augmented_path());
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    cmd.process_group(0);
    #[cfg(windows)]
    let tree: ProcessTree = {
        use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
        cmd.creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW);
        win_job::Job::new()
            .map_err(|e| AiError::ProviderError(format!("failed to create a job object: {e}")))?
    };
    let mut child = cmd
        .spawn()
        .map_err(|e| AiError::ProviderError(format!("failed to spawn CLI: {e}")))?;

    // PID captured pre-wait so we can signal the process group on
    // cancel even after a partial reap.
    #[cfg(unix)]
    let tree: ProcessTree = child.id().map(|p| p as i32);
    #[cfg(windows)]
    if let Err(e) = tree.adopt(&child) {
        let _ = child.kill().await;
        return Err(AiError::ProviderError(format!(
            "failed to put the CLI in a job object: {e}"
        )));
    }

    // Spawn the stdin writer in the background so the parent can start
    // reading stdout immediately. Writer drops its end of the pipe on
    // completion → child sees EOF.
    let writer_cancel = cancel.clone();
    let stdin = child.stdin.take();
    let writer_handle: Option<tokio::task::JoinHandle<()>> = stdin.map(|mut stdin| {
        let body = stdin_body;
        tokio::spawn(async move {
            if let Some(body) = body {
                tokio::select! {
                    _ = writer_cancel.cancelled() => {}
                    res = stdin.write_all(body.as_bytes()) => {
                        let _ = res;
                        let _ = stdin.shutdown().await;
                    }
                }
            }
            // Drop closes stdin.
        })
    });

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AiError::ProviderError("child process has no stdout pipe".to_string()))?;
    let stderr = child.stderr.take();

    // Drain stderr in the background so the child can never block on a
    // full stderr pipe. Capped at STDERR_CAP_BYTES.
    let stderr_handle = stderr.map(|s| {
        tokio::spawn(async move {
            let mut buf: Vec<u8> = Vec::with_capacity(4096);
            let mut reader = BufReader::new(s);
            let mut chunk = [0u8; 1024];
            loop {
                match tokio::io::AsyncReadExt::read(&mut reader, &mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if buf.len() < STDERR_CAP_BYTES {
                            let take = n.min(STDERR_CAP_BYTES - buf.len());
                            buf.extend_from_slice(&chunk[..take]);
                        }
                    }
                }
            }
            buf
        })
    });

    let mut reader = BufReader::new(stdout).lines();
    let parse_result: Result<(), AiError> = loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(cancel_child(&mut child, &tree, stderr_handle, writer_handle).await);
            }
            line = reader.next_line() => {
                match line {
                    Ok(Some(line)) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let value = match serde_json::from_str::<Value>(trimmed) {
                            Ok(v) => v,
                            Err(_) => continue, // skip non-JSON noise
                        };
                        match on_event(value) {
                            Ok(true) => continue,
                            Ok(false) => break Ok(()),
                            Err(e) => break Err(e),
                        }
                    }
                    Ok(None) => break Ok(()),
                    Err(e) => break Err(AiError::ProviderError(format!("stdout read failed: {e}"))),
                }
            }
        }
    };

    // Make sure the writer doesn't outlive the child if the handler
    // bailed early (`Ok(false)`). Aborting drops its stdin handle.
    if let Some(h) = &writer_handle {
        if !h.is_finished() {
            h.abort();
        }
    }

    // Keep draining (and discarding) stdout while the child exits, so a
    // CLI still writing after an early stop neither blocks on a full pipe
    // nor dies of SIGPIPE, and keep honouring `cancel` meanwhile. The
    // drain is aborted once the child is reaped: a grandchild holding the
    // fd must not keep it alive.
    let mut stdout_rest = reader.into_inner();
    let drain_handle = tokio::spawn(async move {
        let _ = tokio::io::copy(&mut stdout_rest, &mut tokio::io::sink()).await;
    });
    let waited = tokio::select! {
        biased;
        _ = cancel.cancelled() => None,
        res = child.wait() => Some(res),
    };
    drain_handle.abort();
    // The CLI is done. A process it left behind may hold the stderr pipe, and
    // the read below would wait for it.
    #[cfg(windows)]
    tree.terminate();
    let exit = match waited {
        Some(res) => res.map_err(|e| AiError::ProviderError(format!("wait failed: {e}")))?,
        None => {
            return Err(cancel_child(&mut child, &tree, stderr_handle, writer_handle).await);
        }
    };

    if let Some(h) = writer_handle {
        let _ = h.await;
    }

    let stderr_bytes = if let Some(h) = stderr_handle {
        h.await.unwrap_or_default()
    } else {
        Vec::new()
    };

    if let Err(e) = parse_result {
        return Err(e);
    }

    if !exit.success() {
        let stderr_text = String::from_utf8_lossy(&stderr_bytes).into_owned();
        let code = exit
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "signal".to_string());
        return Err(AiError::ProviderError(format!(
            "CLI exited with code {code}. stderr: {}",
            stderr_text.trim()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::providers::cli::test_stub;
    use std::time::Duration;

    // Not `-lc`: a login shell sources the user's profile (e.g. a conda
    // hook), which can take seconds under load and trip the poll caps.
    #[cfg(unix)]
    fn bash() -> Command {
        let mut c = Command::new("/bin/bash");
        c.arg("-c");
        c
    }

    #[test]
    fn resolve_binary_returns_clear_error_for_missing() {
        let err = resolve_binary("definitely-not-a-real-binary-zzz")
            .expect_err("missing binary must Err");
        let msg = match err {
            AiError::ProviderError(m) => m,
            other => panic!("unexpected error variant: {other:?}"),
        };
        assert!(msg.contains("definitely-not-a-real-binary-zzz"));
        let prefix = well_known_prefixes().remove(0);
        assert!(msg.contains(&prefix.display().to_string()), "{msg}");
    }

    #[cfg(unix)]
    #[test]
    fn resolve_binary_finds_bash() {
        // bash is virtually guaranteed on dev machines and CI.
        let p = resolve_binary("bash").expect("bash must be resolvable");
        assert!(
            p.found().is_absolute(),
            "resolved path must be absolute: {p:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_jsonl_forwards_events_and_completes() {
        let mut cmd = bash();
        cmd.arg(r#"printf '{"a":1}\n{"a":2}\n'"#);
        let mut events: Vec<Value> = Vec::new();
        let cancel = CancellationToken::new();
        spawn_jsonl(
            cmd,
            None,
            |v| {
                events.push(v);
                Ok(true)
            },
            cancel,
        )
        .await
        .expect("must complete cleanly");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["a"].as_i64(), Some(1));
        assert_eq!(events[1]["a"].as_i64(), Some(2));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_jsonl_skips_malformed_lines() {
        let mut cmd = bash();
        cmd.arg(r#"printf 'not-json\n{"ok":true}\nstill-not\n'"#);
        let mut count = 0;
        spawn_jsonl(
            cmd,
            None,
            |_v| {
                count += 1;
                Ok(true)
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            count, 1,
            "only the valid JSON line should reach the handler"
        );
    }

    #[tokio::test]
    async fn spawn_jsonl_cancellation_kills_child() {
        // Emit one event then sleep — cancel should fire mid-sleep.
        let stub = test_stub::Stub::new(&[r#"out {"a":1}"#, "sleep 30000"]);
        let cmd = stub.binary.command();
        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();
        let received_one = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let received_clone = received_one.clone();
        let fut = spawn_jsonl(
            cmd,
            None,
            move |_v| {
                received_clone.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(true)
            },
            cancel_clone,
        );
        // Poll for the first event being received, then cancel. Avoids
        // racing the bash/spawn startup time on slow CI.
        let received_for_canceller = received_one.clone();
        let canceller = tokio::spawn(async move {
            for _ in 0..100 {
                if received_for_canceller.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            cancel.cancel();
        });
        let result = tokio::time::timeout(Duration::from_secs(10), fut).await;
        canceller.abort();
        let inner = result.expect("must not hang past 10s");
        assert!(
            matches!(inner, Err(AiError::Cancelled)),
            "expected Err(Cancelled), got {inner:?}"
        );
        assert!(
            received_one.load(std::sync::atomic::Ordering::SeqCst),
            "cancel fired before the first event arrived (5 s poll cap hit)"
        );
    }

    /// Regression: once the handler stops early (`Ok(false)`), the wait
    /// for the child to exit must still honour `cancel` and kill it,
    /// instead of blocking until the CLI exits on its own.
    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_jsonl_cancel_after_early_stop_returns_cancelled() {
        let tmp = tempfile::tempdir().unwrap();
        let pid_file = tmp.path().join("child.pid");
        let mut cmd = bash();
        cmd.arg(format!(
            r#"echo $$ > {pid:?}; printf '{{"a":1}}\n'; sleep 30"#,
            pid = pid_file.display().to_string()
        ));
        let cancel = CancellationToken::new();
        let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped_clone = stopped.clone();
        let fut = spawn_jsonl(
            cmd,
            None,
            move |_v| {
                stopped_clone.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(false)
            },
            cancel.clone(),
        );
        // Cancel only after the loop stopped, so the cancel lands in the
        // post-loop wait.
        let canceller = tokio::spawn(async move {
            for _ in 0..100 {
                if stopped.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            cancel.cancel();
            std::time::Instant::now()
        });
        let result = tokio::time::timeout(Duration::from_secs(10), fut).await;
        let returned_at = std::time::Instant::now();
        let cancelled_at = canceller.await.expect("canceller must finish");
        let inner = result.expect("must not wait for the child past 10s");
        assert!(
            matches!(inner, Err(AiError::Cancelled)),
            "expected Err(Cancelled), got {inner:?}"
        );
        let after_cancel = returned_at.saturating_duration_since(cancelled_at);
        assert!(
            after_cancel < Duration::from_secs(2),
            "returned {after_cancel:?} after cancel"
        );
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .expect("child wrote its pid")
            .trim()
            .parse()
            .expect("pid is a number");
        // Safety: signal 0 only checks existence.
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        assert!(!alive, "child {pid} survived cancel");
    }

    /// Regression: a CLI that writes more stdout after the handler stopped
    /// early (`Ok(false)`) must not die of SIGPIPE and turn a successful
    /// turn into "CLI exited with code …".
    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_jsonl_early_stop_tolerates_trailing_stdout() {
        let mut cmd = bash();
        cmd.arg(r#"printf '{"a":1}\n'; sleep 0.2; printf 'tail\n'"#);
        let cancel = CancellationToken::new();
        let result = spawn_jsonl(cmd, None, |_v| Ok(false), cancel).await;
        assert!(result.is_ok(), "expected Ok(()), got {result:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_jsonl_nonzero_exit_includes_stderr() {
        let mut cmd = bash();
        cmd.arg(r#"echo "boom failure" 1>&2; exit 7"#);
        let err = spawn_jsonl(cmd, None, |_| Ok(true), CancellationToken::new())
            .await
            .expect_err("non-zero exit must Err");
        let msg = match err {
            AiError::ProviderError(m) => m,
            other => panic!("unexpected variant: {other:?}"),
        };
        assert!(msg.contains("7"), "msg must contain exit code: {msg}");
        assert!(
            msg.contains("boom failure"),
            "msg must contain stderr: {msg}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_jsonl_handler_returning_false_stops_loop() {
        let mut cmd = bash();
        // Emit three events, but handler stops after the first.
        cmd.arg(r#"printf '{"i":1}\n{"i":2}\n{"i":3}\n'"#);
        let mut count = 0;
        spawn_jsonl(
            cmd,
            None,
            |_| {
                count += 1;
                Ok(false)
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(count, 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_jsonl_writes_stdin_body() {
        let mut cmd = bash();
        // Echo stdin back as a JSON object.
        cmd.arg(r#"body=$(cat); printf '{"got":"%s"}\n' "$body""#);
        let mut got: Option<String> = None;
        spawn_jsonl(
            cmd,
            Some("hello-stdin".to_string()),
            |v| {
                got = v["got"].as_str().map(String::from);
                Ok(true)
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(got.as_deref(), Some("hello-stdin"));
    }

    /// Regression test for Critical #1: a sequential write-then-read
    /// deadlocks once `stdin_body` exceeds the pipe buffer because
    /// the child fills stdout before it finishes reading. With the
    /// concurrent-writer fix, a body larger than the typical 64 KiB
    /// pipe buffer must round-trip cleanly.
    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_jsonl_handles_prompt_larger_than_pipe_buffer() {
        // 256 KiB body — well past macOS / Linux pipe buffer sizes.
        let big_body = "x".repeat(256 * 1024);
        let mut cmd = bash();
        // Child: emit some stdout BEFORE reading stdin, then echo the
        // stdin length back. If the parent is stuck writing, the wc
        // would never run.
        cmd.arg(
            r#"printf '{"phase":"booting"}\n{"phase":"reading"}\n'; n=$(wc -c | tr -d ' '); printf '{"phase":"done","bytes":%s}\n' "$n""#,
        );
        let bytes_seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let bytes_seen_clone = bytes_seen.clone();
        let result = tokio::time::timeout(
            Duration::from_secs(15),
            spawn_jsonl(
                cmd,
                Some(big_body.clone()),
                move |v| {
                    if v.get("phase").and_then(|p| p.as_str()) == Some("done") {
                        if let Some(n) = v.get("bytes").and_then(|n| n.as_u64()) {
                            bytes_seen_clone.store(n as usize, std::sync::atomic::Ordering::SeqCst);
                        }
                    }
                    Ok(true)
                },
                CancellationToken::new(),
            ),
        )
        .await
        .expect("must not deadlock on large prompt (Critical #1 regression)");
        result.expect("spawn_jsonl must complete cleanly");
        assert_eq!(
            bytes_seen.load(std::sync::atomic::Ordering::SeqCst),
            big_body.len(),
            "child must have read the full stdin body"
        );
    }

    /// Regression test for Critical #2: cancellation must kill the
    /// whole process group so grandchildren (e.g. `node` spawned by
    /// `claude`) do not survive as orphans.
    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_jsonl_cancel_kills_grandchild() {
        // Use a marker file inside a tempdir. The bash child spawns
        // a background subshell that sleeps then writes the marker.
        // If process-group kill works, the marker never appears.
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("grandchild-alive");
        let marker_arg = marker.display().to_string();
        let mut cmd = bash();
        cmd.arg(format!(
            // First print a JSON line so the parent knows the
            // grandchild has been backgrounded, then sleep in the
            // foreground bash. Background subshell sleeps a bit
            // longer and then writes the marker.
            r#"(sleep 2; echo done > {marker:?}) & printf '{{"ready":true}}\n'; sleep 30"#,
            marker = marker_arg
        ));
        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();
        let started = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let started_clone = started.clone();
        let fut = spawn_jsonl(
            cmd,
            None,
            move |_v| {
                started_clone.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(true)
            },
            cancel_clone,
        );
        let canceller = tokio::spawn(async move {
            for _ in 0..100 {
                if started.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            cancel.cancel();
        });
        let res = tokio::time::timeout(Duration::from_secs(8), fut).await;
        canceller.abort();
        let inner = res.expect("must not hang past 8s");
        assert!(matches!(inner, Err(AiError::Cancelled)));

        // Wait past the grandchild's sleep window. If the
        // process-group kill worked, the marker file never appears.
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(
            !marker.exists(),
            "grandchild survived cancel and wrote {marker:?} — process-group kill did not propagate"
        );
    }

    /// The same guarantee on Windows, where the Job Object gives it: also when
    /// the future is dropped instead of cancelled.
    #[cfg(windows)]
    #[tokio::test]
    async fn spawn_jsonl_kills_grandchild_on_cancel_and_on_drop() {
        for drop_it in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let marker = tmp.path().join("grandchild-alive");
            let grandchild =
                test_stub::Stub::new(&["sleep 4000", &format!("touch {}", marker.display())]);
            let stub = test_stub::Stub::new(&[
                &format!("spawn {}", grandchild.script().display()),
                r#"out {"ready":true}"#,
                "sleep 30000",
            ]);
            let cancel = CancellationToken::new();
            let ready = std::sync::Arc::new(tokio::sync::Notify::new());
            let ready_tx = ready.clone();
            let run = tokio::spawn(spawn_jsonl(
                stub.binary.command(),
                None,
                move |_v| {
                    ready_tx.notify_one();
                    Ok(true)
                },
                cancel.clone(),
            ));
            tokio::time::timeout(Duration::from_secs(20), ready.notified())
                .await
                .expect("the stub must start its grandchild");
            if drop_it {
                run.abort();
                assert!(run.await.unwrap_err().is_cancelled());
            } else {
                cancel.cancel();
                let result = tokio::time::timeout(Duration::from_secs(8), run).await;
                assert!(matches!(result, Ok(Ok(Err(AiError::Cancelled)))));
            }
            tokio::time::sleep(Duration::from_secs(6)).await;
            assert!(!marker.exists(), "grandchild survived (drop: {drop_it})");
        }
    }

    /// Regression: a process the CLI leaves behind holds the stderr pipe.
    #[cfg(windows)]
    #[tokio::test]
    async fn spawn_jsonl_does_not_wait_for_a_leftover_process() {
        let leftover = test_stub::Stub::new(&["sleep 30000"]);
        let stub = test_stub::Stub::new(&[
            &format!("spawn {}", leftover.script().display()),
            r#"out {"done":true}"#,
        ]);
        let run = spawn_jsonl(
            stub.binary.command(),
            None,
            |_v| Ok(false),
            CancellationToken::new(),
        );
        let result = tokio::time::timeout(Duration::from_secs(15), run).await;
        assert!(matches!(result, Ok(Ok(()))), "{result:?}");
    }

    #[tokio::test]
    async fn probe_output_returns_the_output_or_gives_up() {
        let stub = test_stub::Stub::new(&["out 1.2.3"]);
        let out = probe_output(stub.binary.command(), Duration::from_secs(15))
            .await
            .expect("the probe must run");
        assert!(out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).contains("1.2.3"));

        let stub = test_stub::Stub::new(&["sleep 30000"]);
        let mut hung = stub.binary.command();
        hung.kill_on_drop(true);
        assert!(probe_output(hung, Duration::from_millis(300))
            .await
            .is_none());
    }

    /// The probe starts `node`, which starts `codex.exe`: a timeout ends both.
    #[cfg(windows)]
    #[tokio::test]
    async fn probe_output_timeout_kills_the_whole_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("grandchild-alive");
        let grandchild =
            test_stub::Stub::new(&["sleep 6000", &format!("touch {}", marker.display())]);
        let stub = test_stub::Stub::new(&[
            &format!("spawn {}", grandchild.script().display()),
            "sleep 30000",
        ]);
        let out = probe_output(stub.binary.command(), Duration::from_secs(3)).await;
        assert!(out.is_none());
        tokio::time::sleep(Duration::from_secs(6)).await;
        assert!(!marker.exists(), "the grandchild survived the timeout");
    }

    /// Security (CVE-2024-24576 class): what a user types reaches the CLI as
    /// one argument, whatever it holds.
    #[tokio::test]
    async fn a_hostile_argument_arrives_as_one_argv() {
        let hostile = [r#"" & calc"#, r#"%PATH% ^& calc | "x\" "#, "a\nb", r"tail\"];
        let stub = test_stub::Stub::new(&["args"]);
        let mut cmd = stub.binary.command();
        cmd.args(hostile);
        let mut got = Value::Null;
        spawn_jsonl(
            cmd,
            None,
            |v| {
                got = v;
                Ok(true)
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(got, serde_json::json!(hostile));
    }

    /// Security: a batch file is never the program, with or without arguments.
    #[cfg(windows)]
    #[test]
    fn a_batch_file_is_never_the_program() {
        let tmp = tempfile::tempdir().unwrap();
        for name in ["codex.cmd", "codex.CMD", "codex.bat", "codex.ps1", "codex"] {
            let path = tmp.path().join(name);
            std::fs::write(&path, "@echo off\r\necho hi %*\r\n").unwrap();
            let err = CliBinary::from_file(path).expect_err(name);
            assert!(
                matches!(&err, AiError::ProviderUnsupported(m) if m.contains("not an .exe or an npm shim")),
                "{name}: {err:?}"
            );
        }
        assert!(CliBinary::from_file(PathBuf::from("codex.exe")).is_err());
        assert!(CliBinary::from_file(tmp.path().join("codex.EXE")).is_ok());
    }

    #[test]
    fn augmented_path_prepends_well_known_prefixes() {
        let p = augmented_path();
        let entries: Vec<PathBuf> = std::env::split_paths(&p).collect();
        #[cfg(not(windows))]
        let expected = ["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from);
        #[cfg(windows)]
        let expected = {
            let dir = |var: &str| PathBuf::from(std::env::var_os(var).unwrap());
            [
                dir("APPDATA").join(r"npm"),
                dir("USERPROFILE").join(r".local\bin"),
                dir("LOCALAPPDATA").join(r"Microsoft\WinGet\Links"),
                dir("LOCALAPPDATA").join(r"Programs"),
                dir("USERPROFILE").join(r"scoop\shims"),
                dir("USERPROFILE").join(r".bun\bin"),
            ]
        };
        assert_eq!(entries[..expected.len()], expected);
    }
}
