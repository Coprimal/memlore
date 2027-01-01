//! Headless `--mcp-stdio` byte bridge.
//!
//! Connects stdin/stdout to the GUI process's MCP Unix socket, or on Windows
//! its per-user named pipe (`mcp::pipe_windows`), after checking that the
//! pipe is served and owned by the current user. Does not parse MCP, touch
//! the Keychain, or start Tauri. `rmcp` is not a dependency of this path.

use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;

/// Printed on stderr (never stdout) when the socket is missing or refuses.
pub const REFUSED_MESSAGE: &str = "Memlore is not running, has not been unlocked since launch, or the MCP server is off (Settings → AI → Features).";

/// Printed on stderr when the Windows pipe is served or owned by another
/// user: something other than this user's Memlore holds the pipe name.
#[cfg(windows)]
pub const UNTRUSTED_MESSAGE: &str =
    "Refusing the Memlore MCP pipe: it is not served by Memlore running as the current user.";

/// Same seam as [`crate::mcp::server::default_socket_path`]
/// ([`crate::app_identity::default_mcp_socket_path`]; on Windows
/// [`crate::app_identity::mcp_pipe_name`]), so the bridge always finds the
/// server's endpoint. `None` where this OS has no transport.
pub fn socket_path() -> Option<PathBuf> {
    let socket = crate::app_identity::default_mcp_socket_path(crate::app_identity::APP_IDENTIFIER);
    #[cfg(windows)]
    {
        socket.or_else(crate::mcp::pipe_windows::default_pipe_name)
    }
    #[cfg(not(windows))]
    {
        socket
    }
}

/// Connect / copy failure, always exit code 1. `Unavailable` is the refused
/// message — the bridge cannot tell "app off" from "never unlocked" from
/// "toggle off".
#[derive(Debug)]
pub enum BridgeError {
    Unavailable,
    /// Windows: the pipe's server process or owner is another user.
    #[cfg(windows)]
    Untrusted,
}

impl BridgeError {
    pub fn message(&self) -> &'static str {
        match self {
            Self::Unavailable => REFUSED_MESSAGE,
            #[cfg(windows)]
            Self::Untrusted => UNTRUSTED_MESSAGE,
        }
    }

    /// Always 1. Observed by tests; `run()` / `lib.rs` call `process::exit(1)`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn exit_code(&self) -> ExitCode {
        ExitCode::from(1)
    }
}

#[cfg(unix)]
pub fn connect(path: &Path) -> Result<UnixStream, BridgeError> {
    UnixStream::connect(path).map_err(|_| BridgeError::Unavailable)
}

/// Two blocking threads over a cloned `UnixStream`: stdin→socket and
/// socket→stdout. Returns when the socket hits EOF (GUI stopped or
/// peer closed) so `run()` can return without falling into Tauri.
#[cfg(unix)]
pub(crate) fn copy_bidirectional(
    stream: UnixStream,
    mut input: impl Read + Send + 'static,
    mut output: impl Write,
) {
    let mut to_socket = stream.try_clone().expect("clone MCP socket for stdin copy");
    thread::spawn(move || {
        let _ = io::copy(&mut input, &mut to_socket);
        let _ = to_socket.shutdown(std::net::Shutdown::Write);
    });
    let mut from_socket = stream;
    let _ = io::copy(&mut from_socket, &mut output);
    let _ = output.flush();
}

/// Thin wrapper: copy on success; refuse on stderr + `exit(1)`.
/// Tests call [`connect`] / [`BridgeError`] so they never kill the harness.
pub fn run() {
    let Some(path) = socket_path() else {
        eprintln!("{}", BridgeError::Unavailable.message());
        std::process::exit(1);
    };
    match connect(&path) {
        Ok(stream) => copy_bidirectional(stream, io::stdin(), io::stdout()),
        Err(err) => {
            eprintln!("{}", err.message());
            std::process::exit(1);
        }
    }
}

/// A verified pipe connection plus the runtime its handle is registered with.
#[cfg(windows)]
pub struct PipeConnection {
    runtime: tokio::runtime::Runtime,
    client: tokio::net::windows::named_pipe::NamedPipeClient,
}

/// Opens the pipe and verifies its server and owner before any byte moves.
#[cfg(windows)]
pub fn connect(path: &Path) -> Result<PipeConnection, BridgeError> {
    use crate::mcp::pipe_windows::{connect_verified, ClientError};
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| BridgeError::Unavailable)?;
    let client = runtime
        .block_on(connect_verified(path))
        .map_err(|e| match e {
            ClientError::Unavailable => BridgeError::Unavailable,
            ClientError::Untrusted(reason) => {
                eprintln!("{reason}");
                BridgeError::Untrusted
            }
        })?;
    Ok(PipeConnection { runtime, client })
}

/// Windows copy. A duplex pipe handle opened for synchronous I/O serializes
/// reads and writes (a blocked read would stall every write), so the pipe is
/// driven by tokio (overlapped I/O) and stdin by a thread. Returns when the
/// pipe hits EOF, like the Unix copy.
#[cfg(windows)]
pub(crate) fn copy_bidirectional(
    connection: PipeConnection,
    input: impl Read + Send + 'static,
    output: impl Write,
) {
    let PipeConnection { runtime, client } = connection;
    runtime.block_on(copy_pipe(client, input, output));
}

#[cfg(windows)]
async fn copy_pipe(
    client: tokio::net::windows::named_pipe::NamedPipeClient,
    mut input: impl Read + Send + 'static,
    mut output: impl Write,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(16);
    thread::spawn(move || {
        // Each chunk goes out as one pipe message: keep it within what the
        // server reads in one go (see `pipe_windows::MAX_MESSAGE`).
        let mut buf = vec![0u8; crate::mcp::pipe_windows::MAX_MESSAGE];
        loop {
            match input.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    });

    let (mut from_pipe, mut to_pipe) = tokio::io::split(client);
    let writer = tokio::spawn(async move {
        while let Some(chunk) = rx.recv().await {
            if to_pipe.write_all(&chunk).await.is_err() {
                return;
            }
        }
        // stdin EOF. A pipe has no half-close (`shutdown(Write)` on Unix):
        // on a message-type pipe a zero-length write reaches the server as a
        // 0-byte read (byte-type pipes drop it), which tokio reads as EOF, so
        // the server ends the session and closes the pipe, which ends the
        // copy below.
        let _ = to_pipe.write(&[]).await;
    });

    let mut buf = vec![0u8; 8192];
    loop {
        match from_pipe.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if output.write_all(&buf[..n]).is_err() {
                    break;
                }
                let _ = output.flush();
            }
        }
    }
    let _ = output.flush();
    writer.abort();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::process::ExitCode;
    use std::thread;

    #[cfg(target_os = "macos")]
    #[test]
    fn socket_path_matches_default_socket_path_under_home() {
        use crate::mcp::server::default_socket_path;
        let home = std::env::var_os("HOME").unwrap_or_default();
        let expected = PathBuf::from(home).join("Library/Application Support/app.memlore/mcp.sock");
        assert_eq!(
            socket_path(),
            Some(expected),
            "bridge socket must resolve from $HOME the same way production does"
        );
        assert_eq!(
            socket_path(),
            default_socket_path(),
            "bridge and server must share one socket path"
        );
    }

    // TODO(later): docs/LATER.md (flaky bridge refused-connection test) —
    // failed once under the full parallel suite (2026-10-15), not reproduced
    // 2026-10-16. The panics below now name the failing step if it recurs.
    #[test]
    fn refused_connection_returns_exact_message_and_exit_code_1() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp.sock");
        let stale = UnixListener::bind(&path)
            .unwrap_or_else(|e| panic!("bind stale socket at {path:?}: {e:?}"));
        drop(stale);

        let err = match connect(&path) {
            Err(err) => err,
            Ok(stream) => panic!(
                "stale socket at {path:?} accepted a connection (peer {:?}); \
                 is the listener fd still open somewhere?",
                stream.peer_addr()
            ),
        };
        assert_eq!(
            err.message(),
            "Memlore is not running, has not been unlocked since launch, or the MCP server is off (Settings → AI → Features)."
        );
        assert_eq!(err.exit_code(), ExitCode::from(1));
    }

    #[test]
    fn missing_socket_is_the_same_unavailable_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("missing.sock");

        let err = connect(&path).expect_err("missing socket must be an error path");
        assert_eq!(
            err.message(),
            "Memlore is not running, has not been unlocked since launch, or the MCP server is off (Settings → AI → Features)."
        );
        assert_eq!(err.exit_code(), ExitCode::from(1));
    }

    #[test]
    fn copies_bytes_both_ways_until_peer_eof() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp.sock");
        let listener = UnixListener::bind(&path).expect("bind echo socket");

        let server = thread::spawn(move || {
            let (mut peer, _) = listener.accept().expect("accept");
            let mut buf = Vec::new();
            peer.read_to_end(&mut buf).expect("read client");
            peer.write_all(b"pong:").expect("write prefix");
            peer.write_all(&buf).expect("echo");
        });

        let stream = connect(&path).expect("live socket must connect");
        let mut output = Vec::new();
        copy_bidirectional(stream, &b"ping"[..], &mut output);
        server.join().expect("echo thread");
        assert_eq!(output, b"pong:ping");
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use crate::mcp::pipe_windows::{create_instance, test_pipe_name};
    use std::process::ExitCode;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn missing_pipe_is_the_same_unavailable_error() {
        let err = match connect(&test_pipe_name()) {
            Err(err) => err,
            Ok(_) => panic!("a pipe nobody created must not connect"),
        };
        assert_eq!(
            err.message(),
            "Memlore is not running, has not been unlocked since launch, or the MCP server is off (Settings → AI → Features)."
        );
        assert_eq!(err.exit_code(), ExitCode::from(1));
    }

    /// The Unix echo test over the pipe. The server reads to EOF, so this
    /// also proves the bridge's zero-length write reaches the server as the
    /// end of stdin (a pipe has no half-close).
    #[test]
    fn copies_bytes_both_ways_until_peer_eof() {
        let name = test_pipe_name();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
        let server_name = name.clone();
        let server = thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("server runtime");
            runtime.block_on(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut pipe = create_instance(&server_name, true).expect("create echo pipe");
                ready_tx.send(()).expect("signal ready");
                pipe.connect().await.expect("accept");
                let mut buf = Vec::new();
                pipe.read_to_end(&mut buf).await.expect("read client");
                pipe.write_all(b"pong:").await.expect("write prefix");
                pipe.write_all(&buf).await.expect("echo");
                drop(pipe);
                // Keep the reactor running until the client is done: mio
                // closes the handle (the client's EOF) only once the pending
                // write has completed on it.
                let _ = done_rx.await;
            });
        });
        ready_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("echo pipe never came up");

        let (result_tx, result_rx) = mpsc::channel();
        thread::spawn(move || {
            let connection = match connect(&name) {
                Ok(connection) => connection,
                Err(err) => panic!("this user's pipe must connect: {}", err.message()),
            };
            let mut output = Vec::new();
            copy_bidirectional(connection, &b"ping"[..], &mut output);
            let _ = result_tx.send(output);
        });
        let output = result_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("bridge copy hung: stdin EOF never reached the server, or its close never reached the bridge");
        let _ = done_tx.send(());
        server.join().expect("echo thread");
        assert_eq!(output, b"pong:ping");
    }
}
