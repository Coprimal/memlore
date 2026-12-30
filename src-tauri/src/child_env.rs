//! The environment of the programs Memlore starts, and of its own GStreamer.
//!
//! An AppImage puts its own folders in front of `LD_LIBRARY_PATH`, `PATH` and
//! others, and every child process inherits them. A host tool then loads the
//! AppImage's older libraries and fails, so children get the variables back as
//! they were. The app itself must keep them: WebKit's processes find
//! `libwebkit2gtk` only through `LD_LIBRARY_PATH`.
//!
//! `scripts/linux/linux.sh` puts the same rule into the AppImage's `xdg-open`,
//! which the opener plugin starts with no way to set its environment. Change
//! both together.

#[cfg(any(target_os = "linux", all(test, unix)))]
use std::ffi::OsString;
#[cfg(any(target_os = "linux", all(test, unix)))]
use std::path::{Path, PathBuf};
use std::process::Command;

/// What the AppImage's start scripts set to a value without a path in it.
/// `ARGV0` changes the name a program sees itself started as, in every program
/// that zsh starts.
#[cfg(any(target_os = "linux", all(test, unix)))]
const APPIMAGE_ONLY: [&str; 8] = [
    "APPIMAGE",
    "APPDIR",
    "ARGV0",
    "OWD",
    "GDK_BACKEND",
    "GTK_THEME",
    "GST_REGISTRY_REUSE_PLUGIN_SCANNER",
    "PYTHONDONTWRITEBYTECODE",
];

#[cfg(any(target_os = "linux", all(test, unix)))]
const GST_REGISTRY: &str = "GST_REGISTRY_1_0";
/// Start of the file name that [`set_gstreamer_env`] gives the registry.
#[cfg(any(target_os = "linux", all(test, unix)))]
const GST_REGISTRY_FILE: &str = "gstreamer-registry.";

/// Gives `cmd` the environment of the user's session. Does nothing off Linux
/// and outside an AppImage. Call it before setting variables on `cmd`.
pub(crate) fn use_host_env(cmd: &mut Command) {
    #[cfg(target_os = "linux")]
    for (name, value) in own_changes() {
        match value {
            Some(value) => cmd.env(name, value),
            None => cmd.env_remove(name),
        };
    }
    #[cfg(not(target_os = "linux"))]
    let _ = cmd;
}

/// `PATH` as [`use_host_env`] leaves it; empty when it is not set.
pub(crate) fn host_path() -> String {
    #[cfg(target_os = "linux")]
    if let Some((_, value)) = own_changes().into_iter().find(|(name, _)| name == "PATH") {
        return value
            .and_then(|path| path.into_string().ok())
            .unwrap_or_default();
    }
    std::env::var("PATH").unwrap_or_default()
}

/// `AppHandle::restart` on the main thread, but the new process gets the host's
/// environment. With ours, it would also look for libraries in the mount of this
/// process: once that is gone, any account can create the folder. Returns when
/// this is no AppImage, or when it does not start; then use `restart`.
#[cfg(target_os = "linux")]
pub(crate) fn restart_appimage<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    use tauri::Manager;
    let env = app.env();
    let Some(appimage) = env.appimage.filter(|_| in_appimage()) else {
        return;
    };
    app.cleanup_before_exit();
    let mut cmd = Command::new(appimage);
    use_host_env(&mut cmd);
    // Our start folder is in our mount (`AppRun` moves there).
    cmd.current_dir(relaunch_dir(
        std::env::var_os("OWD"),
        std::env::var_os("HOME"),
    ));
    // The AppImage runtime leaves descriptors open in every program it starts,
    // on purpose: one on its mount (1023) and its keepalive pipe (a low
    // number). Passed on, they would keep the mount of this version, and its
    // runtime, alive as long as the next one runs. So all of them, not 1023 only.
    // SAFETY: the closure runs in the forked child before `exec` and only calls
    // `fcntl`, which is async-signal-safe; it allocates nothing.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            for fd in 3..1024 {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            Ok(())
        });
    }
    match cmd.args(env.args_os.iter().skip(1)).spawn() {
        Ok(_) => std::process::exit(0),
        Err(e) => log::error!("restart: the AppImage did not start: {e}"),
    }
}

/// Where the relaunched AppImage starts: `owd`, the folder the user started this
/// one in, else `home`, else `/`. Never a folder in an AppImage's mount: ours is
/// about to go, and the new runtime reports its start folder as `OWD`.
#[cfg(any(target_os = "linux", all(test, unix)))]
fn relaunch_dir(owd: Option<OsString>, home: Option<OsString>) -> PathBuf {
    [owd, home]
        .into_iter()
        .flatten()
        .map(PathBuf::from)
        .find(|dir| dir.is_absolute() && !in_mount(dir) && dir.is_dir())
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Whether this process runs from the AppImage that `$APPDIR` and `$APPIMAGE`
/// name. Any program started from an AppImage inherits both.
#[cfg(target_os = "linux")]
pub(crate) fn in_appimage() -> bool {
    match (std::env::var_os("APPDIR"), std::env::current_exe()) {
        (Some(appdir), Ok(exe)) => runs_from(Path::new(&appdir), &exe),
        _ => false,
    }
}

#[cfg(target_os = "linux")]
fn own_changes() -> Vec<(OsString, Option<OsString>)> {
    match (std::env::var_os("APPDIR"), std::env::current_exe()) {
        (Some(appdir), Ok(exe)) => host_changes(std::env::vars_os(), Path::new(&appdir), &exe),
        _ => Vec::new(),
    }
}

/// `exe` has its symlinks resolved, `appdir` may not. An empty `appdir` and `/`
/// would hold every program.
#[cfg(any(target_os = "linux", all(test, unix)))]
fn runs_from(appdir: &Path, exe: &Path) -> bool {
    appdir.parent().is_some() && exe.starts_with(resolved(appdir))
}

#[cfg(any(target_os = "linux", all(test, unix)))]
fn resolved(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Whether `path` is in the folder an AppImage is mounted at while it runs.
#[cfg(any(target_os = "linux", all(test, unix)))]
pub(crate) fn in_mount(path: &Path) -> bool {
    path.components()
        .any(|c| c.as_os_str().as_encoded_bytes().starts_with(b".mount_"))
}

/// What to change in `vars` for a child: the new value, or `None` to remove the
/// variable. Drops every entry in the AppImage, also in the mount of an earlier
/// version (`.mount_*`), which an app relaunched after an update still names.
/// The other entries of such a variable stay, except empty ones, and relative
/// ones in the two variables that name code: both mean the current folder, which
/// is in the AppImage.
#[cfg(any(target_os = "linux", all(test, unix)))]
fn host_changes(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
    appdir: &Path,
    exe: &Path,
) -> Vec<(OsString, Option<OsString>)> {
    if !runs_from(appdir, exe) {
        return Vec::new();
    }
    let real_appdir = resolved(appdir);
    let in_appimage =
        |p: &PathBuf| p.starts_with(appdir) || p.starts_with(&real_appdir) || in_mount(p);
    let mut changes = Vec::new();
    for (name, value) in vars {
        let own_registry = name == GST_REGISTRY
            && Path::new(&value)
                .file_name()
                .is_some_and(|f| f.to_string_lossy().starts_with(GST_REGISTRY_FILE));
        if own_registry || APPIMAGE_ONLY.iter().any(|only| name == *only) {
            changes.push((name, None));
            continue;
        }
        let entries: Vec<PathBuf> = std::env::split_paths(&value).collect();
        if !entries.iter().any(in_appimage) {
            continue;
        }
        let names_code = name == "LD_LIBRARY_PATH" || name == "PATH";
        let kept = entries.iter().filter(|p| {
            !p.as_os_str().is_empty() && !in_appimage(p) && (p.is_absolute() || !names_code)
        });
        // Cannot fail: no entry holds the separator they were split at.
        let kept = std::env::join_paths(kept).unwrap_or_default();
        changes.push((name, (!kept.is_empty()).then_some(kept)));
    }
    changes
}

/// Sets what GStreamer reads at its start, here and in WebKit's processes,
/// which inherit it. Call it before any other thread exists. A variable the
/// user has set, even to nothing, stays.
#[cfg(target_os = "linux")]
pub(crate) fn set_gstreamer_env() {
    const FEATURE_RANK: &str = "GST_PLUGIN_FEATURE_RANK";
    if std::env::var_os(FEATURE_RANK).is_none() {
        std::env::set_var(FEATURE_RANK, va_decoders_off());
    }
    // An AppImage's plugins have a new path at every start, so with the shared
    // registry it would make every GStreamer app of the user scan again.
    if in_appimage() && std::env::var_os(GST_REGISTRY).is_none() {
        let Some(dir) = cache_dir() else { return };
        match private_dir(&dir) {
            Ok(()) => std::env::set_var(
                GST_REGISTRY,
                dir.join(format!("{GST_REGISTRY_FILE}{}.bin", std::env::consts::ARCH)),
            ),
            // The logger does not exist yet.
            Err(e) => eprintln!("GStreamer: no registry of our own: {e}"),
        }
    }
}

/// Creates `dir` for this account only. Refuses a symlink in its place.
#[cfg(target_os = "linux")]
fn private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    if std::fs::symlink_metadata(dir)?.is_dir() {
        Ok(())
    } else {
        Err(std::io::ErrorKind::NotADirectory.into())
    }
}

/// Tauri's `app_cache_dir`, which exists only once the app is built. The
/// uninstall deletes it.
#[cfg(target_os = "linux")]
fn cache_dir() -> Option<PathBuf> {
    let absolute = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let base = absolute("XDG_CACHE_HOME").or_else(|| Some(absolute("HOME")?.join(".cache")))?;
    Some(base.join(crate::app_identity::APP_IDENTIFIER))
}

/// Ranks the VA-API video decoders off: in a test VM they crashed WebKit's web
/// process, which leaves a white window. The variable takes exact names only.
/// With several GPUs, the decoders of all but the first carry the name of their
/// device, for example `varenderD129h264dec`, and `vavp9renderD129alphadecodebin`
/// for video with transparency.
#[cfg(target_os = "linux")]
fn va_decoders_off() -> String {
    let mut devices = vec![String::new()];
    if let Ok(entries) = std::fs::read_dir("/dev/dri") {
        devices.extend(
            entries
                .flatten()
                .filter_map(|d| d.file_name().into_string().ok())
                .filter(|name| name.starts_with("renderD")),
        );
    }
    let ranks: Vec<String> = devices
        .iter()
        .flat_map(|device| {
            let decoders = ["h264", "h265", "h266", "vp8", "vp9", "av1", "mpeg2", "jpeg"]
                .map(|codec| format!("va{device}{codec}dec:NONE"));
            let with_alpha =
                ["vp8", "vp9"].map(|codec| format!("va{codec}{device}alphadecodebin:NONE"));
            decoders.into_iter().chain(with_alpha)
        })
        .collect();
    ranks.join(",")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    // An app relaunched from a folder of the old AppImage keeps that mount alive
    // and tells the new one (`OWD`) that the user started it there.
    #[test]
    fn the_relaunched_app_starts_in_a_folder_of_the_host() {
        let home = tempfile::tempdir().unwrap();
        let started = tempfile::tempdir().unwrap();
        let mount = home.path().join(".mount_MemlorAbC/usr");
        std::fs::create_dir_all(&mount).unwrap();
        let os = |p: &Path| Some(p.as_os_str().to_owned());

        for (owd, expected) in [
            (os(started.path()), started.path()),
            (os(&mount), home.path()),
            (os(Path::new("relative")), home.path()),
            (os(&home.path().join("gone")), home.path()),
            (None, home.path()),
        ] {
            assert_eq!(
                relaunch_dir(owd.clone(), os(home.path())),
                expected,
                "{owd:?}"
            );
        }
        assert_eq!(relaunch_dir(os(&mount), None), Path::new("/"));
    }

    #[test]
    fn a_child_gets_the_users_entries_and_none_of_the_appimages() {
        const MOUNT: &str = "/tmp/.mount_MemlorAbC";
        const MOUNTED: &str = "/tmp/.mount_MemlorAbC/usr/bin/memlore";
        const INSTALLED: &str = "/usr/bin/memlore";
        const LEAKED: &str = "/tmp/.mount_MemlorAbC/usr/bin:/usr/bin";
        const OWN_REGISTRY: &str = "/home/me/.cache/app.memlore/gstreamer-registry.x86_64.bin";

        // Expected: `None` for no change, `Some("")` for a removed variable.
        for (appdir, exe, name, value, expected) in [
            (
                MOUNT,
                MOUNTED,
                "LD_LIBRARY_PATH",
                "/tmp/.mount_MemlorAbC/usr/lib:/opt/cuda/lib:",
                Some("/opt/cuda/lib"),
            ),
            (
                MOUNT,
                MOUNTED,
                "LD_LIBRARY_PATH",
                "/tmp/.mount_MemlorAbC/usr/lib/:/tmp/.mount_MemlorAbC/lib/:",
                Some(""),
            ),
            (
                MOUNT,
                MOUNTED,
                "PATH",
                "/tmp/.mount_MemlorAbC/usr/bin:/home/me/bin::/usr/bin",
                Some("/home/me/bin:/usr/bin"),
            ),
            (
                MOUNT,
                MOUNTED,
                "LD_LIBRARY_PATH",
                "/tmp/.mount_MemlorAbC/usr/lib:lib:./lib:/opt/cuda/lib",
                Some("/opt/cuda/lib"),
            ),
            // The mount of the version before an update.
            (
                MOUNT,
                MOUNTED,
                "XDG_DATA_DIRS",
                "/tmp/.mount_MemlorOld/usr/share:/usr/share",
                Some("/usr/share"),
            ),
            // An extracted AppImage has no `.mount_` folder.
            (
                "/opt/app",
                "/opt/app/usr/bin/memlore",
                "PATH",
                "/opt/app/usr/bin:/opt/apps/bin",
                Some("/opt/apps/bin"),
            ),
            (MOUNT, MOUNTED, "APPIMAGE", "/me/M.AppImage", Some("")),
            (MOUNT, MOUNTED, "APPDIR", MOUNT, Some("")),
            (MOUNT, MOUNTED, "GDK_BACKEND", "x11", Some("")),
            (MOUNT, MOUNTED, "GST_REGISTRY_1_0", OWN_REGISTRY, Some("")),
            // The user's own values.
            (MOUNT, MOUNTED, "GST_REGISTRY_1_0", "/me/reg.bin", None),
            (MOUNT, MOUNTED, "PATH", "/usr/bin::/bin", None),
            // A .deb started from the terminal of an AppImage.
            (MOUNT, INSTALLED, "PATH", LEAKED, None),
            (MOUNT, INSTALLED, "GDK_BACKEND", "x11", None),
            // No AppImage, though every program is "in" these.
            ("", MOUNTED, "PATH", LEAKED, None),
            ("/", INSTALLED, "PATH", LEAKED, None),
        ] {
            let expected: Vec<(OsString, Option<OsString>)> = expected
                .map(|v| (name.into(), (!v.is_empty()).then(|| v.into())))
                .into_iter()
                .collect();
            assert_eq!(
                host_changes(
                    [(name.into(), value.into())],
                    Path::new(appdir),
                    Path::new(exe)
                ),
                expected,
                "{name}={value} APPDIR={appdir} exe={exe}"
            );
        }
    }
}
