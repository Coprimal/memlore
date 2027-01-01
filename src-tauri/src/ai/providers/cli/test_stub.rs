//! A stand-in CLI for tests that must run on every OS (Windows has no script a
//! CLI provider may start). It is this test executable, run again so that only
//! [`stub_cli`] runs. libtest takes every argument after `--` as a test name,
//! so the provider's own flags are ignored, as a shell stub ignores them.
//!
//! The stub follows a script, one step per line:
//!
//! - `out <text>` prints a line
//! - `args` prints the caller's arguments as a JSON array
//! - `sleep <ms>` waits
//! - `touch <path>` creates a file
//! - `spawn <script>` starts another stub and does not wait for it
//! - `last-message <text>` writes to the path after `--output-last-message`

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use super::runtime::CliBinary;

const SCRIPT_ARG: &str = "memlore-stub-script=";

/// Write `steps` as `<dir>/stub.txt` and return the CLI that follows them.
pub fn write(dir: &Path, steps: &[&str]) -> CliBinary {
    let script = dir.join("stub.txt");
    std::fs::write(&script, steps.join("\n")).unwrap();
    CliBinary::with_prefix_args(std::env::current_exe().unwrap(), stub_args(&script))
}

/// A stub in its own temporary folder.
pub struct Stub {
    #[cfg_attr(not(windows), allow(dead_code))]
    dir: tempfile::TempDir,
    pub binary: CliBinary,
}

impl Stub {
    pub fn new(steps: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let binary = write(dir.path(), steps);
        Self { dir, binary }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn script(&self) -> PathBuf {
        self.dir.path().join("stub.txt")
    }
}

fn stub_args(script: &Path) -> Vec<OsString> {
    let (_crate, module) = module_path!().split_once("::").unwrap();
    let mut last = OsString::from(SCRIPT_ARG);
    last.push(script);
    vec![
        format!("{module}::stub_cli").into(),
        "--exact".into(),
        "--nocapture".into(),
        "--test-threads=1".into(),
        "--".into(),
        last,
    ]
}

/// Not a test: the body of the stub. Does nothing in a normal test run.
#[test]
fn stub_cli() {
    let args: Vec<String> = std::env::args().collect();
    let Some(at) = args.iter().position(|a| a.starts_with(SCRIPT_ARG)) else {
        return;
    };
    let caller_args = &args[at + 1..];
    let mut out = std::io::stdout();
    // libtest has already printed `test … ... ` on this line.
    writeln!(out).unwrap();
    for step in std::fs::read_to_string(&args[at][SCRIPT_ARG.len()..])
        .unwrap()
        .lines()
    {
        let (op, value) = step.split_once(' ').unwrap_or((step, ""));
        match op {
            "out" => writeln!(out, "{value}").unwrap(),
            "args" => writeln!(out, "{}", serde_json::json!(caller_args)).unwrap(),
            "sleep" => std::thread::sleep(std::time::Duration::from_millis(value.parse().unwrap())),
            "touch" => std::fs::write(value, "").unwrap(),
            "spawn" => {
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args(stub_args(Path::new(value)))
                    .spawn()
                    .unwrap();
            }
            "last-message" => {
                let flag = caller_args
                    .iter()
                    .position(|a| a == "--output-last-message")
                    .unwrap();
                std::fs::write(&caller_args[flag + 1], value).unwrap();
            }
            other => panic!("unknown stub step {other}"),
        }
        out.flush().unwrap();
    }
    std::process::exit(0);
}
