//! npm `.cmd` shims, resolved to the program they start.
//!
//! `npm install -g` puts a `<name>.cmd` batch file on the PATH. Starting a
//! batch file with arguments goes through `cmd.exe`, which parses them again:
//! a prompt holding `" & calc` could run a command (CVE-2024-24576 class). So
//! Memlore never starts a `.cmd` or `.bat`. It reads the shim, takes the
//! program out of it and starts that program directly.
//!
//! The shim must match one of the files npm's `cmd-shim` writes, line for line.
//! Anything else (another tool's shim, an edited file) is refused.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Real shims are under 500 bytes.
const MAX_SHIM_BYTES: u64 = 4096;

/// The first lines of every shim since `cmd-shim` 4 (npm 7).
const HEAD: &str =
    "@ECHO off\nGOTO start\n:find_dp0\nSET dp0=%~dp0\nEXIT /b\n:start\nSETLOCAL\nCALL :find_dp0\n";

/// `cmd-shim` 4 to 8 (npm 7 to 11), for a script with a `node` shebang.
const NODE_V4: &str = "\nIF EXIST \"%dp0%\\node.exe\" (\n  SET \"_prog=%dp0%\\node.exe\"\n) ELSE (\n  SET \"_prog=node\"\n  SET PATHEXT=%PATHEXT:;.JS;=;%\n)\n\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \"%dp0%\\";

/// `cmd-shim` 9 (npm 12), for a script with a `node` shebang.
const NODE_V9: &str = "\nIF EXIST \"%dp0%\\node.exe\" (\n  SET \"_prog=%dp0%\\node.exe\"\n) ELSE (\n  SET \"_prog=node\"\n)\n\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & set PATHEXT=%PATHEXT:;.JS;=;% & \"%_prog%\"  \"%dp0%\\";

/// What a shim starts, relative to the shim's own folder.
#[derive(Debug, PartialEq, Eq)]
enum Target<'a> {
    /// `node <script>`
    Node(&'a str),
    /// A native `.exe` (npm's `claude`).
    Exe(&'a str),
}

fn parse(text: &str) -> Option<Target<'_>> {
    let body = text.strip_prefix(HEAD)?;
    for node in [NODE_V4, NODE_V9] {
        if let Some(rest) = body.strip_prefix(node) {
            let script = rest.strip_suffix("\" %*\n")?;
            return is_package_file(script, &["js", "cjs", "mjs"]).then_some(Target::Node(script));
        }
    }
    let exe = body.strip_prefix("\"%dp0%\\")?.strip_suffix("\"   %*\n")?;
    is_package_file(exe, &["exe"]).then_some(Target::Exe(exe))
}

/// `node_modules\…\<file>.<one of exts>`, made of plain names only. The strict
/// character set leaves no room for a quote, a `%variable%`, `..`, a drive, a
/// stream or a second command.
fn is_package_file(target: &str, exts: &[&str]) -> bool {
    target.starts_with("node_modules\\")
        && target.split('\\').all(|part| {
            !part.is_empty()
                && !part.ends_with('.')
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '-' | '_' | '.'))
        })
        && exts
            .iter()
            .any(|ext| target.strip_suffix(ext).is_some_and(|s| s.ends_with('.')))
}

/// The program `shim` starts and the arguments that come before the caller's.
/// `None` when the shim is not one npm writes, or when its program is missing.
/// `find_node` gives the `node.exe` to use when none sits next to the shim.
pub(super) fn resolve(
    shim: &Path,
    find_node: impl FnOnce() -> Option<PathBuf>,
) -> Option<(PathBuf, Vec<OsString>)> {
    if std::fs::metadata(shim).ok()?.len() > MAX_SHIM_BYTES {
        return None;
    }
    let text = std::fs::read_to_string(shim).ok()?.replace("\r\n", "\n");
    let dir = shim.parent()?;
    let file_in_dir = |relative: &str| {
        let path = relative
            .split('\\')
            .fold(dir.to_path_buf(), |p, part| p.join(part));
        path.is_file().then_some(path)
    };
    match parse(&text)? {
        Target::Exe(exe) => Some((file_in_dir(exe)?, Vec::new())),
        Target::Node(script) => {
            let script = file_in_dir(script)?;
            let node = file_in_dir("node.exe").or_else(find_node)?;
            Some((node, vec![script.into_os_string()]))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Written by cmd-shim 9.0.2 for @openai/codex and @anthropic-ai/claude-code.
    const CODEX_V9: &str = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n)\r\n\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & set PATHEXT=%PATHEXT:;.JS;=;% & \"%_prog%\"  \"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n";
    const CLAUDE_V9: &str = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\"%dp0%\\node_modules\\@anthropic-ai\\claude-code\\bin\\claude.exe\"   %*\r\n";
    // Written by cmd-shim 7.0.0 (same text from 4 to 8).
    const CODEX_V7: &str = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n  SET PATHEXT=%PATHEXT:;.JS;=;%\r\n)\r\n\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n";

    /// An npm prefix holding both packages, with `text` as `<name>.cmd`.
    fn npm_dir(name: &str, text: &str) -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        for file in [
            "node_modules/@openai/codex/bin/codex.js",
            "node_modules/@anthropic-ai/claude-code/bin/claude.exe",
        ] {
            let path = tmp.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        let shim = tmp.path().join(name);
        std::fs::write(&shim, text).unwrap();
        (tmp, shim)
    }

    fn script_in(dir: &Path) -> PathBuf {
        ["node_modules", "@openai", "codex", "bin", "codex.js"]
            .iter()
            .fold(dir.to_path_buf(), |p, part| p.join(part))
    }

    #[test]
    fn real_npm_shims_resolve_to_their_program() {
        for text in [CODEX_V7, CODEX_V9] {
            let (dir, shim) = npm_dir("codex.cmd", text);
            let node = PathBuf::from("/nodejs/node.exe");
            let (program, args) = resolve(&shim, || Some(node.clone())).expect("must resolve");
            assert_eq!(program, node);
            assert_eq!(args, vec![script_in(dir.path()).into_os_string()]);

            // As in the shim: a node.exe next to it wins.
            let local = dir.path().join("node.exe");
            std::fs::write(&local, "x").unwrap();
            assert_eq!(resolve(&shim, || Some(node)).unwrap().0, local);
        }

        let (dir, shim) = npm_dir("claude.cmd", CLAUDE_V9);
        let (program, args) = resolve(&shim, || None).expect("must resolve");
        assert!(program.starts_with(dir.path()) && program.ends_with("bin/claude.exe"));
        assert!(args.is_empty());
    }

    #[test]
    fn a_shim_npm_did_not_write_is_refused() {
        let target = "node_modules\\@openai\\codex\\bin\\codex.js";
        let hostile = [
            String::new(),
            "@echo off\r\nnode \"%~dp0\\codex.js\" %*\r\n".to_string(),
            // An added line, before, inside or after the template.
            format!("calc.exe\r\n{CODEX_V9}"),
            CODEX_V9.replace("SETLOCAL\r\n", "SETLOCAL\r\ncalc.exe\r\n"),
            format!("{CODEX_V9}calc.exe\r\n"),
            // Another program than node.
            CODEX_V9.replace("_prog=node\"", "_prog=calc\""),
            // Arguments between the program and the script.
            CODEX_V9.replace("\"%_prog%\"  ", "\"%_prog%\" --require evil.js "),
            // Targets outside node_modules, or not a plain path.
            CODEX_V9.replace(target, "codex.js"),
            CODEX_V9.replace(target, "node_modules\\..\\..\\evil.js"),
            CODEX_V9.replace(target, "node_modules\\C:\\evil.js"),
            CODEX_V9.replace(target, "node_modules\\%TEMP%\\evil.js"),
            CODEX_V9.replace(target, "node_modules\\a.js\" & calc & \"b.js"),
            CODEX_V9.replace(target, "node_modules\\a.js\r\ncalc\r\n.js"),
            CODEX_V9.replace(target, "node_modules\\\\server\\evil.js"),
            CODEX_V9.replace("codex.js", "codex.cmd"),
            CLAUDE_V9.replace("claude.exe", "claude.bat"),
        ];
        for text in hostile {
            let (_dir, shim) = npm_dir("codex.cmd", &text);
            assert_eq!(
                resolve(&shim, || Some(PathBuf::from("/nodejs/node.exe"))),
                None,
                "must refuse:\n{text}"
            );
        }
    }

    #[test]
    fn a_shim_without_its_program_is_refused() {
        let (dir, shim) = npm_dir("codex.cmd", CODEX_V9);
        assert_eq!(resolve(&shim, || None), None, "no node.exe anywhere");
        std::fs::remove_file(script_in(dir.path())).unwrap();
        assert_eq!(
            resolve(&shim, || Some(PathBuf::from("/nodejs/node.exe"))),
            None,
            "no script"
        );
    }
}
