#!/usr/bin/env bash
#
# Build and test Memlore for Linux in the two shared VMPal Linux build VMs
# (Agent OS, Ubuntu 22.04), driven from this Mac with `vmpal exec`/`vmpal cp`.
# The VMs share nothing with the Mac: each run copies the sources in and the
# results out.
#
#   aarch64 -> the arm64 build VM (registry role build-arm64)
#   x86_64  -> the amd64 build VM (registry role build-amd64, through Rosetta)
#
# VM ids come from the registry /Volumes/Thi2TB/vmpal-build/linux-vms.conf
# (outside git; names in the global CLAUDE.md "The VMs"). Mac side:
# /Volumes/Thi2TB/vmpal-build/Memlore/<arm64|amd64>/{logs,listings,bundle,incoming}.
# VM side: /build/Memlore/{incoming,src,rustup,cargo,target,cache,listings},
# owned by the build account `builder`, which runs every cargo step.
# The transport is scripts/linux/vmpal-common.sh: the shared Linux lock
# ~/.vmpal-locks/linux.lock (exit 75 when another session holds it), one Linux
# VM at a time, and a run stops only the VM it started. The interface is
# defined in the plan README
# (docs/plans/2026-12-03-desktop-cross-platform-foundation/README.md).
#
# Every subcommand prints `LINUX OK <subcommand> <arch>` as its last line on
# success and exits non-zero otherwise. pnpm/node never run inside a VM:
# node_modules belongs to the Mac. The repo-root dotenv file never enters a VM
# (an empty placeholder stands in for it). Only check, test, test-keyring,
# test-media, test-speech and bundle forward environment variables: the compile-time secret
# names in SECRET_NAMES that are set here, by name through `vmpal exec --env
# NAME` (never a value in argv or output). Every cargo build/check/clippy/test
# call passes --locked and --manifest-path src-tauri/Cargo.toml (or runs from
# src-tauri): the prologue cds to the copied checkout root, which has no
# Cargo.toml. Long runs: `caffeinate -i bash scripts/linux/linux.sh …`.
set -euo pipefail

# Keep equal to the Mac's Rust toolchain (`rustc -V`).
RUST_TOOLCHAIN="1.99.0"
# Pinned cargo-sweep (crates.io latest when this was written).
CARGO_SWEEP_VERSION="0.8.0"
SSD_VOLUME="/Volumes/Thi2TB"
MAC_BASE="$SSD_VOLUME/vmpal-build/Memlore"
VM_BASE="/build/Memlore"
# The build image execs as root, and root ignores file modes (permission-denial
# tests pass wrongly, a test can write to /). Every cargo/rustup/tauri step
# runs as this ordinary account, which setup creates and which owns $VM_BASE;
# only apt and folder setup run as root.
VM_USER="builder"
# From root in the VM to VM_USER. setpriv execs in place (exit status, timeout
# and signals unchanged) and keeps the environment, so --env secrets survive;
# the scripts set HOME/USER/LOGNAME themselves.
AS_BUILDER=(setpriv --reuid="$VM_USER" --regid="$VM_USER" --init-groups --)
# Every setup/check/test/bundle step in the VM; vmpal's own default is 2h.
VM_TIMEOUT="12h"
# The single apt list; the Linux plan extends it. Bundle-time packages
# (Linux plan 1.3): gstreamer1.0-plugins-good/-bad (h264parse), libfuse2, and
# binutils (strings/objdump for bundle-guards.sh); `file` and `xdg-utils` are
# already listed. xvfb (Linux plan 1.4): the x86_64 dev bundle's headless launch.
# gnome-keyring and dbus-x11 (Linux plan 3.3): test-keyring's throwaway keyring.
# gstreamer1.0-plugins-ugly (x264enc) and gstreamer1.0-libav (avdec_h264) (Linux
# plan 4.4): test-media's H.264 encoder and decoder. libheif1 (Linux plan 6.2,
# with its HEVC decoder libde265 on 22.04): test-media's HEIC previews.
# The build VMs' minimal image lacks ca-certificates (curl over https), xz-utils,
# procps (ps/pkill/pgrep) and xauth (xvfb-run).
APT_PACKAGES="build-essential pkg-config ca-certificates curl xz-utils procps xauth file git strace xdg-utils perl patchelf libwebkit2gtk-4.1-dev libgtk-3-dev libsoup-3.0-dev libjavascriptcoregtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libdbus-1-dev libssl-dev libxdo-dev libasound2-dev libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev gstreamer1.0-plugins-good gstreamer1.0-plugins-bad libfuse2 binutils xvfb gnome-keyring dbus-x11 gstreamer1.0-plugins-ugly gstreamer1.0-libav libheif1"
# The subset of APT_PACKAGES installed for tests only (keyring, extra codecs,
# libheif). Every `setup` writes the libraries of their closure to
# listings/test-only-libs.txt, which `bundle` keeps out of the AppImage.
TEST_ONLY_PACKAGES="gnome-keyring dbus-x11 gstreamer1.0-plugins-ugly gstreamer1.0-libav libheif1"
# The GTK 3 input modules of IBus and Fcitx 5, installed without their daemons.
# The GTK plugin of linuxdeploy copies every input module of the build VM: without
# these no input method (Vietnamese, Chinese, ...) works in the AppImage, which runs
# as an X11 client. The .deb uses the modules of the system.
INPUT_METHOD_PACKAGES="ibus-gtk3 fcitx5-frontend-gtk3"
# The packages whose GStreamer plugins a bundle may ship: the ones APT_PACKAGES
# installs or pulls in (core, base, good, bad, x, gl). The build VMs are shared,
# so a plugin another project installed is skipped, never staged.
GSTREAMER_PLUGIN_PACKAGES="libgstreamer1.0-0 gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-x gstreamer1.0-gl"
# Every tool the AppImage bundler runs or copies into the AppImage, one
# "<SHA256> <URL>" per line; the tool is the file name at the end of the URL.
# tauri-bundler 2.8.1 (tauri-cli 2.10.1) would fetch the same files unverified,
# some from moving URLs (src/bundle/linux/appimage/linuxdeploy.rs,
# prepare_tools): on a CLI update, compare this list with that function. The
# runtime becomes the executable header of the shipped AppImage.
# The two .sh URLs name a commit, so their content cannot change. All the others
# are release assets: their owners can replace a file under the same tag and
# name, dated tags included. There only the SHA256 protects, and a replaced file
# stops the build.
APPIMAGE_TOOL_PINS="\
072f17c0895a85c490282fe5395c5007e5fc75da727e553b3b8fb680feb11578 https://github.com/tauri-apps/binary-releases/releases/download/apprun-old/AppRun-aarch64
f30140a43a0a59e46db21bdefdf749b9e9f2c6946e92afabbacf98b8ae73fb4f https://github.com/tauri-apps/binary-releases/releases/download/apprun-old/AppRun-x86_64
b12b5cc57bd0921e1f98d73f58aa364503bc1a27f54b7a69fd2870bce7fa2f55 https://github.com/tauri-apps/binary-releases/releases/download/linuxdeploy/linuxdeploy-aarch64.AppImage
e762bea85c8eb0d4b3508d46e5c1f037f717d0f9303ae3b4aafc8b04991fa1ef https://github.com/tauri-apps/binary-releases/releases/download/linuxdeploy/linuxdeploy-x86_64.AppImage
83c292149274965a865dcd44c135cfca8ba28c6b7de3eb628d4b8b5f248af17c https://github.com/linuxdeploy/linuxdeploy-plugin-appimage/releases/download/1-alpha-20250213-1/linuxdeploy-plugin-appimage-aarch64.AppImage
992d502a248e14ab185448ddf6f6e7d25558cb84d4623c354c3af350c25fccb3 https://github.com/linuxdeploy/linuxdeploy-plugin-appimage/releases/download/1-alpha-20250213-1/linuxdeploy-plugin-appimage-x86_64.AppImage
7804c9eef13e59bf2783aad9882ef9db8f3f3f9e8d631874b1d348d550a3693f https://raw.githubusercontent.com/tauri-apps/linuxdeploy-plugin-gtk/596310ad881b83cabe8cb47b032232a250ebe5ec/linuxdeploy-plugin-gtk.sh
c107b49d84edbffc6ab226ed1007e0626a4f7aa2c3a36b7782bef62351d49e94 https://raw.githubusercontent.com/tauri-apps/linuxdeploy-plugin-gstreamer/2a2e67491c32995a3f279ad0ecbe77abd512b42a/linuxdeploy-plugin-gstreamer.sh
00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444 https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-aarch64
2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64"
# The fixed update-test endpoint, exported inside the VM in
# `bundle --mode update-test` only; never taken from the caller.
UPDATE_TEST_ENDPOINT="http://127.0.0.1:8765/latest.json"
# The only variables a VM ever receives (check/test/bundle), and only the
# ones set in the caller's environment.
SECRET_NAMES=(GDRIVE_CLIENT_ID GDRIVE_CLIENT_SECRET GOOGLE_FONTS_API_KEY MEMLORE_MAPKIT_TOKEN)

usage() {
  cat >&2 <<EOF
usage:
  bash scripts/linux/linux.sh <aarch64|x86_64> setup            # apt deps, rustup, tauri-cli, cargo-sweep in the existing build VM (idempotent)
  bash scripts/linux/linux.sh <aarch64|x86_64> check            # only libloading for openh264-sys2, cargo check --locked --all-targets, then clippy (report-only)
  bash scripts/linux/linux.sh <aarch64|x86_64> test [filter]    # cargo test --locked --workspace
  bash scripts/linux/linux.sh aarch64 test-keyring             # the ignored Secret Service tests, each session on a throwaway gnome-keyring
  bash scripts/linux/linux.sh <aarch64|x86_64> test-media      # the video_backend and heic_preview tests with real codecs; a missing codec fails
  bash scripts/linux/linux.sh <aarch64|x86_64> test-speech <mac dir>
      (the ignored speech-to-text test; the folder holds silero_vad.onnx, tinypar.tpar, <pack>.tzf, one <language>.wav and its <language>.txt)
  bash scripts/linux/linux.sh <aarch64|x86_64> bundle --mode dev|rc [--out <mac dir>]
  bash scripts/linux/linux.sh <aarch64|x86_64> bundle --mode update-test [--app-version <x.y.z>] [--out <mac dir>]
      (MEMLORE_WRITE_APPDIR_ALLOWLIST=1 with --mode dev rewrites scripts/linux/appdir-usrlib-<arch>.txt)
  bash scripts/linux/linux.sh <aarch64|x86_64> sweep           # cargo sweep --time 7 on the arch's target dir
EOF
  exit 1
}

die() {
  echo "error: $*" >&2
  exit 1
}

# bash 5 on the Mac (Homebrew): associative arrays and $EPOCHREALTIME.
[ "${BASH_VERSINFO[0]}" -ge 5 ] || die "needs bash 5 or newer (this is $BASH_VERSION); run it with Homebrew's bash"
[ $# -ge 2 ] || usage
arch="$1"
sub="$2"
shift 2
case "$arch" in
  aarch64) vm_arch=arm64 ;;
  x86_64) vm_arch=amd64 ;;
  *) usage ;;
esac
filter=""
mode=""
out=""
app_version=""
speech_dir=""
case "$sub" in
  setup | check | sweep) [ $# -eq 0 ] || usage ;;
  test-keyring)
    [ $# -eq 0 ] || usage
    [ "$arch" = aarch64 ] || die "test-keyring runs in the arm64 build VM only"
    ;;
  test-media) [ $# -eq 0 ] || usage ;;
  test-speech)
    [ $# -eq 1 ] && [ -n "$1" ] || usage
    # Relative to the caller's directory, before the cd to the checkout below.
    case "$1" in /*) speech_dir="$1" ;; *) speech_dir="$PWD/$1" ;; esac
    ;;
  test)
    [ $# -le 1 ] || usage
    filter="${1:-}"
    ;;
  bundle)
    while [ $# -gt 0 ]; do
      case "$1" in
        --mode) [ $# -ge 2 ] || usage; mode="$2"; shift 2 ;;
        --out) [ $# -ge 2 ] && [ -n "$2" ] || usage; out="$2"; shift 2 ;;
        --app-version) [ $# -ge 2 ] || usage; app_version="$2"; shift 2 ;;
        *) usage ;;
      esac
    done
    case "$mode" in
      dev | rc) [ -z "$app_version" ] || die "--app-version is for --mode update-test only" ;;
      update-test)
        app_version="${app_version:-0.0.1}"
        [[ "$app_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] ||
          die "--app-version '$app_version' is not <major>.<minor>.<patch>"
        ;;
      *) die "bundle needs --mode dev, rc or update-test" ;;
    esac
    # Relative to the caller's directory, before the cd to the checkout below.
    case "$out" in "" | /*) ;; *) out="$PWD/$out" ;; esac
    ;;
  *) usage ;;
esac

role="build-$vm_arch"
role_name="the $vm_arch build VM"
# This arch's Mac folder (logs, listings, copied-back bundles, the outgoing tar).
M="$MAC_BASE/$vm_arch"

# The checkout is the repo that holds this script.
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
cd "$root"

# shellcheck source=scripts/linux/vmpal-common.sh
source "$root/scripts/linux/vmpal-common.sh"

# Preflight stage 1 is Mac-only (arguments above, the volume here, each
# subcommand's own checks and pnpm build); a refused run never takes the lock
# or starts a VM.
[ -d "$SSD_VOLUME" ] || die "Thi2TB is not mounted (no $SSD_VOLUME)"
mkdir -p "$M/logs" "$M/listings" "$M/bundle" "$M/incoming"

# Prologue of every in-VM script: $1 is the copied checkout, $2 the VM's
# project folder. The rest of the arguments are subcommand-specific.
# shellcheck disable=SC2016 # expanded inside the VM
BUILDER_PRELUDE='set -euo pipefail
export HOME="/home/$(id -un)" USER="$(id -un)" LOGNAME="$(id -un)"
'
# shellcheck disable=SC2016 # expanded inside the VM
ENV_PROLOGUE="$BUILDER_PRELUDE"'root="$1"; B="$2"; shift 2
export RUSTUP_HOME="$B/rustup" CARGO_HOME="$B/cargo" CARGO_TARGET_DIR="$B/target" XDG_CACHE_HOME="$B/cache"
CARGO_BUILD_JOBS="$(nproc)"
export CARGO_BUILD_JOBS PATH="$CARGO_HOME/bin:$PATH"
cd "$root"
'

# The forwarded secrets (`--env NAME` pairs), set by forward_secrets.
ENV_ARGS=()

# Runs `vmpal exec` in the build VM with a 12h timeout; "$@" are exec's
# options, then -- and the program.
run_in_vm() {
  local rc=0
  "${VMPAL[@]}" exec "$vm" --timeout "$VM_TIMEOUT" "$@" || rc=$?
  [ "$rc" != 124 ] || echo "error: timed out in $role_name after $VM_TIMEOUT" >&2
  return "$rc"
}

# Runs "$ENV_PROLOGUE$1" in the build VM as VM_USER, with the forwarded
# secrets and the remaining arguments.
in_machine() {
  local script="$1"
  shift
  run_in_vm "${ENV_ARGS[@]+"${ENV_ARGS[@]}"}" -- "${AS_BUILDER[@]}" \
    /bin/bash -c "$ENV_PROLOGUE$script" memlore-linux "$VM_BASE/src" "$VM_BASE" "$@"
}

# Runs "$1" in the build VM as VM_USER without the prologue (no cd, no
# secrets), with the remaining arguments.
as_builder() {
  local script="$1"
  shift
  run_in_vm -- "${AS_BUILDER[@]}" /bin/bash -c "$BUILDER_PRELUDE$script" memlore-linux "$@"
}

# Runs "$1" in the build VM as root (the build image's exec account), without
# the prologue (no cd, no secrets), with the remaining arguments.
as_root() {
  local script="$1"
  shift
  run_in_vm -- /bin/bash -c "set -euo pipefail
$script" memlore-linux "$@"
}

# A short probe in the build VM (vmpal's default timeout).
vm_probe() { "${VMPAL[@]}" exec "$vm" -- "$@"; }

# --- preflight, stage 2: the VM ----------------------------------------------
# After stage 1: registry, VM exists, lock (with the cleanup trap), no other
# Linux VM running, start if stopped, ready, not busy, --env forwarding, arch,
# glibc 2.35, clock skew within 2 s.
vm_preflight() {
  local state others busy probe t0 t1 now
  vm="$(vp_registry "$role")" ||
    die "$role_name is the '$role=' line of $VP_REGISTRY (names: global CLAUDE.md \"The VMs\"); setup does not create the VM"
  state="$(vp_state "$vm")"
  [ "$state" != missing ] ||
    die "$role_name ($role=$vm in $VP_REGISTRY) does not exist in VMPal; creating it is the user's call (global CLAUDE.md \"The VMs\"); setup does not create it"

  # The EXIT/INT/TERM traps are set by start_log, which always runs first.
  VP_SESSION="${MEMLORE_VMPAL_SESSION:-linux.sh:$$}"
  vp_lock_acquire "linux.sh $arch $sub" "$vm"
  # Holding the lock: the shared log is this run's now.
  cat "$log" >"$log_final"
  rm -f "$log"
  log="$log_final"
  if [ "$VP_LOCK_TAKEN" = 1 ]; then
    say "==> Linux lock taken (session $VP_SESSION)"
  else
    say "==> Linux lock already held by this session ($VP_SESSION)"
  fi
  others="$(vp_other_linux_running "$vm")" || die "could not read the state of the registry's VMs"
  [ -z "$others" ] ||
    die "another Linux VM is running (one Linux VM at a time; this run never stops it): $others"

  vp_start_if_stopped "$vm"
  vp_wait_ready "$vm"
  busy="$(vp_busy "$vm")"
  [ -z "$busy" ] || die "$role_name is busy ($busy); wait, or ask the session that holds it"
  vp_tools_ok "$vm" ||
    die "$role_name does not forward a variable by name (vmpal exec --env NAME needs VMPal Tools 0.35 or newer)"
  probe="$(vm_probe dpkg --print-architecture)" || die "dpkg --print-architecture failed in $role_name"
  [ "$probe" = "$vm_arch" ] || die "$role_name is $probe, expected $vm_arch"
  probe="$(vm_probe ldd --version 2>&1)" || die "ldd --version failed in $role_name"
  probe="${probe%%$'\n'*}"
  [[ "$probe" == *" 2.35" ]] || die "$role_name has \"$probe\", expected glibc 2.35"
  t0="$EPOCHREALTIME"
  now="$(vm_probe date +%s.%N)" || die "date failed in $role_name"
  t1="$EPOCHREALTIME"
  awk -v a="$t0" -v b="$t1" -v v="$now" 'BEGIN { exit !(v >= a - 2 && v <= b + 2) }' ||
    die "the clock of $role_name ($now) is more than 2 s off this Mac's ($t0 .. $t1); cargo could miss an edit"
  say "==> $role_name ready: $vm_arch, glibc 2.35, clock within 2 s, --env forwarding works"
}

# Stops the VM if this run started it, then releases the lock if this run took
# it, before the last line; the EXIT trap does the same on a failure.
vm_finish() {
  if [ -n "$VP_STARTED_VM" ]; then
    say "==> stopping $role_name (this run started it)"
    vp_stop_if_started || die "could not stop $role_name"
  fi
  if [ "$VP_LOCK_TAKEN" = 1 ]; then
    vp_lock_release
    say "==> Linux lock released"
  fi
}

# Copies the sources into the VM: the tracked and untracked-not-ignored files
# of src-tauri, scripts/linux and package.json that exist, plus dist/ when
# present, with their directories (so mtimes, and cargo's freshness, survive).
# In the VM they are unpacked into src.new, an empty dotenv placeholder is
# added, then src.new replaces src (deleted files go too).
sync_src() {
  local list="$M/incoming/src.list" tarball="$M/incoming/src.tar" f d n=0 out dirs
  local -A seen=()
  : >"$list"
  while IFS= read -r -d '' f; do
    # -c also lists files deleted in the working tree.
    [ -f "$f" ] || [ -L "$f" ] || [ -d "$f" ] || continue
    case "${f##*/}" in
      .env | .env.* | *.env) die "refusing to copy \"$f\" into a VM: a dotenv file" ;;
    esac
    if [ -d "$f" ] && [ ! -L "$f" ]; then
      [ -n "${seen[$f]:-}" ] || { seen[$f]=1; printf '%s\0' "$f" >>"$list"; }
      continue
    fi
    # Its not-yet-listed parent directories, outermost first.
    d="$f"
    dirs=()
    while [[ "$d" == */* ]]; do
      d="${d%/*}"
      [ -z "${seen[$d]:-}" ] || break
      seen[$d]=1
      dirs=("$d" "${dirs[@]}")
    done
    [ "${#dirs[@]}" -eq 0 ] || printf '%s\0' "${dirs[@]}" >>"$list"
    printf '%s\0' "$f" >>"$list"
    n=$((n + 1))
  done < <(
    git ls-files -z -co --exclude-standard -- src-tauri scripts/linux package.json
    [ ! -d dist ] || find dist -print0
  )
  [ "$n" -gt 0 ] || die "no source files to copy (git ls-files listed none)"
  COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata --no-recursion --null -cf "$tarball" -T "$list" ||
    die "tar of the sources failed"
  "${VMPAL[@]}" cp "$tarball" "$vm:$VM_BASE/incoming/src.tar" >/dev/null ||
    die "copying the sources into $role_name failed"
  rm -f "$tarball" "$list"
  # vmpal cp writes as root; VM_USER unpacks, so it owns every copied file.
  # shellcheck disable=SC2016 # expanded inside the VM
  as_root 'chown "$2:$2" "$1"' "$VM_BASE/incoming/src.tar" "$VM_USER" ||
    die "handing the sources to $VM_USER in $role_name failed"
  # shellcheck disable=SC2016 # expanded inside the VM
  out="$(as_builder '
    base="$1"; n="$2"
    cd "$base"
    rm -rf src.new src.old
    mkdir src.new
    tar --no-same-owner -xf incoming/src.tar -C src.new
    rm -f incoming/src.tar
    got="$(find src.new \( -type f -o -type l \) | wc -l)"
    [ "$got" -eq "$n" ] || { echo "error: unpacked $got files, the Mac sent $n" >&2; exit 1; }
    dotenv="$(find src.new \( -name .env -o -name ".env.*" -o -name "*.env" \))"
    [ -z "$dotenv" ] || { echo "error: a dotenv file is in the copied sources: $dotenv" >&2; exit 1; }
    # Another worktree may have built here since: its build is newer than the Mac
    # mtime of a file that differs, and cargo would keep it. So such a file counts
    # as changed now, and an equal one keeps the later time of the two.
    if [ -d src ]; then
      find src.new -type f -printf "%P\0" | while IFS= read -r -d "" f; do
        if ! cmp -s "src/$f" "src.new/$f"; then
          touch "src.new/$f"
        elif [ "src/$f" -nt "src.new/$f" ]; then
          touch -r "src/$f" "src.new/$f"
        fi
      done
    fi
    # build.rs watches the repo-root dotenv (rerun-if-changed): a missing file
    # would rerun it, and rebuild the app crate, on every run. Empty reads as
    # missing; an old mtime keeps cargo fresh.
    : >src.new/.env
    touch -d @1 src.new/.env
    [ ! -s src.new/.env ] || { echo "error: the dotenv placeholder is not empty" >&2; exit 1; }
    if [ -d src ]; then mv src src.old; fi
    mv src.new src
    rm -rf src.old
    echo "sources: $n files, dotenv placeholder: empty"
  ' "$VM_BASE" "$n")" || die "unpacking the sources in $role_name failed"
  say "==> $out"
}

# --- setup -------------------------------------------------------------------
# Stage 1 of setup (Mac only): the tauri-cli version to install and the
# manifest's [profile.dev] block.
setup_preflight() {
  local cli_pkg="$root/node_modules/@tauri-apps/cli/package.json"
  [ -f "$cli_pkg" ] || die "no $cli_pkg; run pnpm install on the Mac first"
  cli_version="$(json_field "$cli_pkg" version)"
  [[ "$cli_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] ||
    die "unexpected @tauri-apps/cli version '$cli_version' in $cli_pkg"
  # A build VM has no ~/.cargo/config.toml, so the manifest's block is the only one.
  if ! grep -qx '\[profile\.dev\]' src-tauri/Cargo.toml ||
    ! grep -qxF '[profile.dev.package."*"]' src-tauri/Cargo.toml; then
    die "src-tauri/Cargo.toml has no [profile.dev] / [profile.dev.package.\"*\"] block (keep it identical to ~/.cargo/config.toml)"
  fi
}

setup_steps() {
  echo "==> 1/9 account $VM_USER; folders: Mac $M/{logs,listings,bundle,incoming}, VM $VM_BASE/{incoming,src,rustup,cargo,target,cache,listings}, owned by $VM_USER"
  # shellcheck disable=SC2016 # expanded inside the VM
  as_root '
    base="$1"; user="$2"
    id -u "$user" >/dev/null 2>&1 || useradd -m -s /bin/bash "$user"
    for d in incoming src rustup cargo target cache listings; do mkdir -p "$base/$d"; done
    chown -R "$user:$user" "$base"
  ' "$VM_BASE" "$VM_USER"

  echo "==> 2/9 $role_name ($role in the registry): ready, $vm_arch, glibc 2.35 (checked above)"
  # A dummy variable, never a secret: --env values reach the build account.
  ENV_ARGS=(--env MEMLORE_ENV_PROBE)
  # shellcheck disable=SC2016 # expanded inside the VM
  MEMLORE_ENV_PROBE=builder-env-probe in_machine '
    user="$1"
    [ "$(id -un)" = "$user" ] || { echo "error: the build steps run as $(id -un), expected $user" >&2; exit 1; }
    [ "${MEMLORE_ENV_PROBE:-}" = builder-env-probe ] ||
      { echo "error: a variable forwarded by --env does not reach $user" >&2; exit 1; }
    echo "build steps run as $(id -un) (uid $(id -u)), HOME=$HOME; --env variables reach it"
  ' "$VM_USER"
  ENV_ARGS=()

  echo "==> 3/9 apt packages"
  # shellcheck disable=SC2016 # expanded inside the VM
  as_root '
    # $1 and $2 are space-separated package lists (word splitting intended).
    if dpkg -s $1 $2 >/dev/null 2>&1; then
      echo "apt packages already installed"
    else
      apt-get update -qq
      DEBIAN_FRONTEND=noninteractive apt-get install -y -qq $1
      DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends $2
    fi
  ' "$APT_PACKAGES" "$INPUT_METHOD_PACKAGES"

  echo "==> 4/9 Rust $RUST_TOOLCHAIN"
  # shellcheck disable=SC2016 # expanded inside the VM
  in_machine '
    toolchain="$1"
    fresh=0
    if [ ! -x "$CARGO_HOME/bin/rustup" ]; then
      echo "installing rustup into $B"
      init="$(mktemp)"
      curl --proto "=https" --tlsv1.2 -sSf https://sh.rustup.rs -o "$init"
      sh "$init" -y --no-modify-path --default-toolchain "$toolchain" --profile minimal -c rustfmt -c clippy
      rm -f "$init"
      fresh=1
    fi
    case "$(rustc -V 2>/dev/null || true)" in
      "rustc $toolchain "*)
        if cargo clippy -V >/dev/null 2>&1 && rustfmt -V >/dev/null 2>&1; then
          if [ "$fresh" = 1 ]; then echo "$(rustc -V) installed"; else echo "$(rustc -V) already installed"; fi
        else
          rustup component add --toolchain "$toolchain" rustfmt clippy
        fi
        ;;
      *)
        rustup toolchain install "$toolchain" --profile minimal -c rustfmt -c clippy
        rustup default "$toolchain"
        ;;
    esac
    case "$(rustc -V)" in "rustc $toolchain "*) ;; *) echo "error: rustc is $(rustc -V), expected $toolchain" >&2; exit 1 ;; esac
  ' "$RUST_TOOLCHAIN"

  echo "==> 5/9 tauri-cli $cli_version"
  # shellcheck disable=SC2016 # expanded inside the VM
  in_machine '
    cli_version="$1"
    if [ "$(cargo tauri -V 2>/dev/null || true)" = "tauri-cli $cli_version" ]; then
      echo "tauri-cli $cli_version already installed"
    else
      echo "installing tauri-cli $cli_version"
      build="$XDG_CACHE_HOME/tauri-cli-build"
      rm -rf "$build"
      CARGO_TARGET_DIR="$build" cargo install tauri-cli --version "=$cli_version" --locked
      rm -rf "$build"
      [ "$(cargo tauri -V)" = "tauri-cli $cli_version" ] ||
        { echo "error: cargo tauri -V is \"$(cargo tauri -V)\" after install" >&2; exit 1; }
    fi
  ' "$cli_version"

  echo "==> 6/9 cargo-sweep $CARGO_SWEEP_VERSION"
  # shellcheck disable=SC2016 # expanded inside the VM
  in_machine '
    sweep_version="$1"
    installed() { cargo install --list | grep -qx "cargo-sweep v$sweep_version:"; }
    if installed; then
      echo "cargo-sweep $sweep_version already installed"
    else
      echo "installing cargo-sweep $sweep_version"
      build="$XDG_CACHE_HOME/cargo-sweep-build"
      rm -rf "$build"
      CARGO_TARGET_DIR="$build" cargo install cargo-sweep --version "=$sweep_version" --locked
      rm -rf "$build"
      installed || { echo "error: cargo-sweep $sweep_version missing after install" >&2; exit 1; }
    fi
  ' "$CARGO_SWEEP_VERSION"

  echo "==> 7/9 [profile.dev] in src-tauri/Cargo.toml"
  echo "[profile.dev] block present (checked on the Mac before the VM started)"

  echo "==> 8/9 versions"
  # shellcheck disable=SC2016 # expanded inside the VM
  in_machine '
    rustc -V
    rustc -vV | sed -n "s/^host: /rustc host: /p"
    cargo -V
    cargo tauri -V
    echo "cargo-sweep $(cargo install --list | sed -n "s/^cargo-sweep v\(.*\):$/\1/p")"
    echo "glibc: $(ldd --version 2>&1 | sed -n 1p)"
    echo "webkit2gtk-4.1 / gstreamer-1.0: $(pkg-config --modversion webkit2gtk-4.1 gstreamer-1.0 | tr "\n" " ")"
  '

  echo "==> 9/9 test-only closure -> $VM_BASE/listings/test-only-libs.txt, copied to $M/listings"
  local p others=""
  for p in $APT_PACKAGES $INPUT_METHOD_PACKAGES libwebkit2gtk-4.1-0 libgtk-3-0; do
    case " $TEST_ONLY_PACKAGES " in *" $p "*) ;; *) others="$others $p" ;; esac
  done
  # shellcheck disable=SC2016 # expanded inside the VM
  in_machine '
    tests="$1"; others="$2"
    out="$B/listings/test-only-libs.txt"
    mkdir -p "$B/listings"
    # Installed packages of the Depends/Pre-Depends closure of $@ (no recommends).
    closure() {
      [ $# -gt 0 ] || return 0
      apt-cache depends --recurse --important --no-recommends --no-suggests "$@" >"$tmp/deps"
      grep -v "^[[:space:]<]" "$tmp/deps" | sed "s/:.*//" | LC_ALL=C sort -u >"$tmp/names" || true
      LC_ALL=C comm -12 "$tmp/names" "$tmp/installed"
    }
    tmp="$(mktemp -d)"
    trap '\''rm -rf "$tmp"'\'' EXIT
    dpkg-query -W -f="\${db:Status-Abbrev} \${Package}\n" | sed -n "s/^ii *//p" | sed "s/:.*//" | LC_ALL=C sort -u >"$tmp/installed"
    # Word splitting of the two package lists is intended.
    # shellcheck disable=SC2086
    closure $tests >"$tmp/test"
    # shellcheck disable=SC2086
    closure $others >"$tmp/other"
    LC_ALL=C comm -23 "$tmp/test" "$tmp/other" >"$tmp/only"
    : >"$tmp/libs"
    while IFS= read -r pkg; do
      dpkg -L "$pkg" | sed "s|.*/||" | grep -E "\.so(\.|$)" >>"$tmp/libs" || true
    done <"$tmp/only"
    LC_ALL=C sort -u "$tmp/libs" >"$out"
    echo "test-only packages: $(wc -l <"$tmp/only"), libraries: $(wc -l <"$out") -> $out"
  ' "$TEST_ONLY_PACKAGES" "$others"
  rm -f "$M/listings/test-only-libs.txt"
  "${VMPAL[@]}" cp "$vm:$VM_BASE/listings/test-only-libs.txt" "$M/listings/test-only-libs.txt" >/dev/null ||
    die "copying test-only-libs.txt out of $role_name failed"
  [ -f "$M/listings/test-only-libs.txt" ] || die "no $M/listings/test-only-libs.txt after the copy"
  echo "copied to $M/listings/test-only-libs.txt"
}

do_setup() {
  setup_preflight
  start_log setup
  vm_preflight
  # pipefail: a failed step makes the pipeline, and so the script, fail.
  setup_steps 2>&1 | tee -a "$log"
  vm_finish
  say "LINUX OK setup $arch"
}

# --- shared by check / test / sweep / bundle ---------------------------------

# setup ran: the build account owns the project folder, and its toolchain (and
# the given extra cargo tools) are in the VM.
require_setup() {
  # shellcheck disable=SC2016 # expanded inside the VM
  as_root '
    arch="$1"; base="$2"; user="$3"; bin="$2/cargo/bin"; shift 3
    id -u "$user" >/dev/null 2>&1 ||
      { echo "error: no account $user; run: bash scripts/linux/linux.sh $arch setup" >&2; exit 1; }
    [ "$(stat -c %U "$base")" = "$user" ] ||
      { echo "error: $base is not owned by $user; run: bash scripts/linux/linux.sh $arch setup" >&2; exit 1; }
    for tool in cargo "$@"; do
      [ -x "$bin/$tool" ] ||
        { echo "error: no $tool in $bin; run: bash scripts/linux/linux.sh $arch setup" >&2; exit 1; }
    done
  ' "$arch" "$VM_BASE" "$VM_USER" "$@" || die "$role_name is not set up"
}

# Fails unless the openh264 crate only loads Cisco's library at run time: its
# `source` feature would compile the codec into the binary. Runs on the Mac, as
# cargo resolves the Linux target without building. The output is captured first,
# so a failing `cargo tree` fails the check.
check_openh264_features() {
  local target="$arch-unknown-linux-gnu" tree features
  tree="$(cd "$root/src-tauri" && cargo tree --locked -e features -i openh264-sys2 --target "$target")" ||
    die "cargo tree failed for $target"
  features="$(sed -n 's/.*openh264-sys2 feature "\([^"]*\)".*/\1/p' <<<"$tree" | sort -u)"
  [ "$features" = libloading ] ||
    die "openh264-sys2 must have only the feature libloading for $target, found: ${features:-none}"
  say "==> openh264-sys2 for $target: only the feature libloading"
}

# Starts the subcommand's log (on the Mac; the VM's output streams into it).
# Until the lock is taken, lines go to this run's own pre-log: the shared log
# may be another run's live log. vm_preflight moves them over once it holds the
# lock; the EXIT trap (vp_cleanup) removes a pre-log left by a refused run.
start_log() {
  log_final="$M/logs/$1-$arch.log"
  log="$M/incoming/$1-$arch.$$.pre.log"
  : >"$log"
  # vp_cleanup returns the exit status; under set -e a non-zero one would end
  # the trap before the rm, so it is guarded (the status still stands).
  trap 'vp_cleanup || true; rm -f "$M/incoming/$sub-$arch.$$.pre.log"' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  echo "==> $role_name $1 (full log: \"$log_final\")"
}

# Prints a harness line to the terminal and to the log.
say() { printf '%s\n' "$*" | tee -a "$log"; }

# The terminal shows only these lines of a run; the log has all of it.
show() { grep --line-buffered -E '^[[:space:]]*(==> |test result:|[Ww]arn|[Ee]rror)' || true; }

# Runs a command with its output appended to the log and filtered to the
# terminal. pipefail makes the pipeline's status the command's own status.
run_logged() {
  "$@" 2>&1 | tee -a "$log" | show
}

# Forwards, by name only, the secrets set in the caller's environment:
# ENV_ARGS gets one `--env NAME` pair per set name.
forward_secrets() {
  local name
  ENV_ARGS=()
  for name in "${SECRET_NAMES[@]}"; do
    if [ -n "${!name+x}" ]; then
      ENV_ARGS+=(--env "$name")
      say "==> secret $name: set"
    else
      say "==> secret $name: unset"
    fi
  done
}

# --- check -------------------------------------------------------------------
do_check() {
  start_log check
  check_openh264_features
  vm_preflight
  require_setup cargo-clippy
  sync_src
  forward_secrets
  say "==> cargo check --locked --all-targets"
  # shellcheck disable=SC2016 # expanded inside the VM
  run_logged in_machine 'cargo check --locked --all-targets --manifest-path src-tauri/Cargo.toml' ||
    die "cargo check failed in $role_name; full log: \"$log\""

  # Report-only: clippy never fails the subcommand.
  local clippy_log="$M/logs/clippy-$arch.log" clippy_rc=0 warnings
  say "==> cargo clippy --locked --all-targets (report-only, log: \"$clippy_log\")"
  # shellcheck disable=SC2016 # expanded inside the VM
  in_machine 'cargo clippy --locked --all-targets --manifest-path src-tauri/Cargo.toml' \
    >"$clippy_log" 2>&1 || clippy_rc=$?
  # Count diagnostics, not cargo's "generated N warnings" summaries.
  warnings="$(grep -E '^warning' "$clippy_log" | grep -cvE 'generated [0-9]+ warnings?' || true)"
  say "==> clippy: ${warnings:-0} warning(s), exit $clippy_rc (report-only)"
  vm_finish
  say "LINUX OK check $arch"
}

# --- test --------------------------------------------------------------------
do_test() {
  start_log test
  vm_preflight
  require_setup
  sync_src
  forward_secrets
  say "==> cargo test --locked --workspace${filter:+ $filter}"
  local rc=0
  # shellcheck disable=SC2016 # expanded inside the VM
  run_logged in_machine '
    # No ordinary test may reach a keyring of the build account.
    export DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent/memlore-test-bus
    filter="$1"
    set -- test --locked --workspace --manifest-path src-tauri/Cargo.toml
    # Build first: with 8 GB and one compiler per core the kernel sometimes
    # kills rustc on the big test crates (signal 9). Only then build once more,
    # with fewer jobs; what was built stays. Any other failure ends the run.
    out="$(mktemp)"
    trap '\''rm -f "$out"'\'' EXIT
    if ! cargo "$@" --no-run 2>&1 | tee "$out"; then
      grep -qE "signal:? 9" "$out" || exit 101
      echo "==> a compiler was killed (signal 9); one more build with 2 jobs"
      cargo "$@" --no-run --jobs 2 || exit 101
    fi
    [ -z "$filter" ] || set -- "$@" "$filter"
    cargo "$@"
  ' "$filter" || rc=$?
  # Green means: cargo exit 0, zero warnings, no failed run and at least one
  # passed test. Cargo's own line about a killed build is not a warning.
  if [ "$rc" -eq 0 ] &&
    LC_ALL=C awk '/^warning/ && !/^warning: build failed, waiting/ { f = 1 } END { exit f }' "$log" &&
    ! grep -q 'test result: FAILED' "$log" &&
    grep -qE 'test result: ok\. [1-9][0-9]* passed' "$log"; then
    vm_finish
    say "LINUX OK test $arch"
    return 0
  fi
  die "test is not green in $role_name (cargo exit $rc; a ^warning line, a FAILED result or no passed test fails it); full log: \"$log\""
}

# --- test-keyring ------------------------------------------------------------
# The ignored tests of os_key_store::linux, in D-Bus sessions with a throwaway
# gnome-keyring each: the locked-collection test leaves its keyring locked, and
# the last session opens that keyring with a daemon that never unlocks it. The daemon, and any service the bus activates, gets a temp HOME, so
# the build account's own keyring is never opened; cargo gets the real HOME and
# a dead session bus, and only the tests get the throwaway bus.
# shellcheck disable=SC2016 # expanded inside the VM
KEYRING_SCRIPT='
dpkg -s gnome-keyring dbus-x11 >/dev/null 2>&1 ||
  { echo "error: gnome-keyring or dbus-x11 is not installed; run: bash scripts/linux/linux.sh aarch64 setup" >&2; exit 1; }
tmp="$(mktemp -d)"
trap '\''rm -rf "$tmp"'\'' EXIT
export CARGO_REAL_HOME="$HOME"

# Runs inside dbus-run-session; "$@" are the test filters and libtest options.
in_session() {
  set -euo pipefail
  unlock=--unlock
  [ -z "${KEYRING_STAYS_LOCKED:-}" ] || unlock=
  gnome-keyring-daemon --foreground $unlock --components=secrets \
    < <(printf memlore-test-keyring) >/dev/null &
  daemon=$!
  # Wait for it: session 3 reuses the runtime dir of session 2.
  trap '\''kill "$daemon" 2>/dev/null || true; wait "$daemon" 2>/dev/null || true'\'' EXIT
  i=0
  until dbus-send --session --print-reply --dest=org.freedesktop.DBus / \
    org.freedesktop.DBus.NameHasOwner string:org.freedesktop.secrets | grep -q "boolean true"; do
    i=$((i + 1))
    [ "$i" -le 50 ] || { echo "error: gnome-keyring did not take org.freedesktop.secrets within 10 s" >&2; exit 1; }
    sleep 0.2
  done
  env HOME="$CARGO_REAL_HOME" MEMLORE_TEST_KEYRING_BUS="$DBUS_SESSION_BUS_ADDRESS" \
    DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent/memlore-test-bus \
    cargo test --locked --manifest-path src-tauri/Cargo.toml "$@"
}
export -f in_session

keyring_session() {
  local dir="$tmp/$1"
  shift
  mkdir -p "$dir/data"
  [ -d "$dir/run" ] || mkdir -m 0700 "$dir/run"
  env -u GNOME_KEYRING_CONTROL HOME="$dir" XDG_DATA_HOME="$dir/data" XDG_RUNTIME_DIR="$dir/run" \
    dbus-run-session -- /bin/bash -c "in_session \"\$@\"" in_session "$@"
}

echo "==> session 1: round trip, dev and prod"
keyring_session one os_key_store::linux:: -- --ignored --test-threads=1 --skip locked_collection
echo "==> session 2: locked collection"
keyring_session two os_key_store::linux::tests::locked_collection_maps_to_cancelled -- --ignored --exact
echo "==> session 3: the keyring of session 2, never unlocked"
KEYRING_STAYS_LOCKED=1 keyring_session two \
  os_key_store::linux::tests::locked_collection_never_opened_still_shows_the_item -- --ignored --exact
'

do_test_keyring() {
  start_log test-keyring
  vm_preflight
  require_setup
  sync_src
  forward_secrets
  local rc=0 passed
  run_logged in_machine "$KEYRING_SCRIPT" || rc=$?
  # A filter that matches nothing also exits 0, so count what ran.
  passed="$(sed -n 's/^test result: ok\. \([0-9]*\) passed.*/\1/p' "$log" | awk '{ n += $1 } END { print n + 0 }')"
  [ "$rc" -eq 0 ] || die "test-keyring failed in $role_name (exit $rc); full log: \"$log\""
  [ "$passed" -ge 5 ] || die "test-keyring ran only $passed test(s), expected at least 5; full log: \"$log\""
  say "==> keyring tests: $passed passed"
  vm_finish
  say "LINUX OK test-keyring $arch"
}

# --- test-media --------------------------------------------------------------
# The video_backend and heic_preview tests, ignored ones (network, libheif)
# included. In the plain `test` run the video ones skip when a codec is missing;
# MEMLORE_REQUIRE_MEDIA_TESTS makes that a failure here, and the named tests must
# show up as passed.
do_test_media() {
  start_log test-media
  vm_preflight
  require_setup
  sync_src
  forward_secrets
  say "==> cargo test --locked video_backend, then heic_preview (media tests required)"
  local rc=0 name
  # shellcheck disable=SC2016 # expanded inside the VM
  run_logged in_machine '
    dpkg -s gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly gstreamer1.0-libav libheif1 >/dev/null 2>&1 ||
      { echo "error: a GStreamer codec package or libheif1 is not installed; run linux.sh setup for this arch" >&2; exit 1; }
    # No ordinary test may reach a keyring of the build account.
    export DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent/memlore-test-bus
    export MEMLORE_REQUIRE_MEDIA_TESTS=1
    cargo test --locked --manifest-path src-tauri/Cargo.toml video_backend -- --include-ignored
    cargo test --locked --manifest-path src-tauri/Cargo.toml heic_preview -- --include-ignored
  ' || rc=$?
  [ "$rc" -eq 0 ] || die "test-media failed in $role_name (exit $rc); full log: \"$log\""
  for name in gstreamer_poster_from_fixture gstreamer_poster_marker_stops_a_retry \
    gstreamer_transcode_refuses_truncated_source gstreamer_transcode_shrinks_fixture \
    openh264_pinned_cisco_build_loads openh264_codec_decodes_and_encodes \
    heic_fixture_decodes_to_capped_jpeg heic_huge_declared_size_is_refused \
    heic_crop_does_not_hide_the_coded_size heic_library_limit_covers_tiles_and_spares_panoramas \
    heic_preview_is_not_stored_after_delete_or_lock; do
    grep -q "$name \.\.\. ok" "$log" || die "test-media did not run $name; full log: \"$log\""
  done
  vm_finish
  say "LINUX OK test-media $arch"
}

# --- test-speech -------------------------------------------------------------
# The ignored real-model test of ai::speech: file and live recognition of one
# recording. The models are not in the repository; they come from a Mac folder
# and leave the VM with the run.
do_test_speech() {
  local tarball="$M/incoming/speech.tar" rc=0 f lang
  local -a files=() wavs=()
  for f in "$speech_dir"/*.wav; do [ ! -f "$f" ] || wavs+=("${f##*/}"); done
  [ "${#wavs[@]}" -eq 1 ] || die "test-speech needs exactly one .wav in \"$speech_dir\", found ${#wavs[@]}"
  lang="${wavs[0]%.wav}"
  for f in "$speech_dir"/*.tzf; do [ ! -f "$f" ] || files+=("${f##*/}"); done
  [ "${#files[@]}" -ge 1 ] || die "test-speech needs a .tzf pack in \"$speech_dir\""
  files+=(silero_vad.onnx tinypar.tpar "$lang.wav" "$lang.txt")
  for f in "${files[@]}"; do [ -f "$speech_dir/$f" ] || die "no $f in \"$speech_dir\""; done

  start_log test-speech
  vm_preflight
  require_setup
  sync_src
  forward_secrets
  # -h: the folder may hold links to the models.
  COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -h -cf "$tarball" -C "$speech_dir" -- "${files[@]}" ||
    die "tar of the speech files failed"
  "${VMPAL[@]}" cp "$tarball" "$vm:$VM_BASE/incoming/speech.tar" >/dev/null || rc=$?
  rm -f "$tarball"
  [ "$rc" -eq 0 ] || die "copying the speech files into $role_name failed"
  # shellcheck disable=SC2016 # expanded inside the VM
  as_root 'chown "$2:$2" "$1"' "$VM_BASE/incoming/speech.tar" "$VM_USER" ||
    die "handing the speech files to $VM_USER in $role_name failed"
  say "==> cargo test --locked --workspace recognizes_supplied_recording ($lang)"
  # shellcheck disable=SC2016 # expanded inside the VM
  run_logged in_machine '
    # Gone at the end of the run, also when it fails.
    trap '\''rm -rf "$B/speech" "$B/incoming/speech.tar"'\'' EXIT
    rm -rf "$B/speech"
    mkdir "$B/speech"
    tar --no-same-owner -xf "$B/incoming/speech.tar" -C "$B/speech"
    rm -f "$B/incoming/speech.tar"
    # No ordinary test may reach a keyring of the build account.
    export DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent/memlore-test-bus
    export MEMLORE_SPEECH_MODELS_DIR="$B/speech" MEMLORE_SPEECH_WAV="$B/speech/$1.wav"
    cargo test --locked --workspace --manifest-path src-tauri/Cargo.toml \
      recognizes_supplied_recording -- --ignored
  ' "$lang" || rc=$?
  [ "$rc" -eq 0 ] || die "test-speech failed in $role_name (exit $rc); full log: \"$log\""
  # A filter that matches nothing also exits 0.
  grep -q 'recognizes_supplied_recording \.\.\. ok' "$log" ||
    die "test-speech did not run the test; full log: \"$log\""
  vm_finish
  say "LINUX OK test-speech $arch"
}

# --- sweep -------------------------------------------------------------------
do_sweep() {
  local size
  start_log sweep
  vm_preflight
  require_setup cargo-sweep
  sync_src
  # shellcheck disable=SC2016 # expanded inside the VM
  size="$(as_root 'du -sh "$1"' "$VM_BASE")" || die "du failed in $role_name"
  say "==> before: $size"
  # cargo-sweep finds the target dir with cargo metadata, so it honours the
  # prologue's CARGO_TARGET_DIR ($B/target). It has no --locked flag.
  # shellcheck disable=SC2016 # expanded inside the VM
  in_machine 'cargo sweep --time 7 src-tauri' 2>&1 | tee -a "$log" ||
    die "cargo sweep failed in $role_name; full log: \"$log\""
  # shellcheck disable=SC2016 # expanded inside the VM
  size="$(as_root 'du -sh "$1"' "$VM_BASE")" || die "du failed in $role_name"
  say "==> after: $size"
  as_root 'df -h /' 2>&1 | tee -a "$log" || die "df failed in $role_name"
  vm_finish
  say "LINUX OK sweep $arch"
}

# --- bundle ------------------------------------------------------------------
# In-VM part of `bundle`: $1 target triple, $2 arch, $3 the expected
# version, $4 productName, $5 deb package name, $6 mode (dev|rc|update-test),
# $7 tauri.linux.conf.json's deb depends (", "-joined, for the guards), $8 the
# fixed update-test endpoint, $9 1 to write the usr/lib allow-list (dev only),
# ${10} the packages whose GStreamer plugins may ship, ${11} APPIMAGE_TOOL_PINS.
# The modes differ only in data: profile dir, cargo args, identity, version.
# shellcheck disable=SC2016 # expanded inside the VM
BUNDLE_SCRIPT='
triple="$1"; arch="$2"; version="$3"; product="$4"; package="$5"; mode="$6"
deb_depends="$7"; endpoint="$8"; write_allowlist="$9"; plugin_packages="${10}"
tool_pins="${11}"
case "$mode" in dev) profile_name=debug ;; *) profile_name=release ;; esac
profile="$CARGO_TARGET_DIR/$triple/$profile_name"
bundle_dir="$profile/bundle"
listings="$B/listings"
codecs="$root/scripts/linux/excluded-codecs.txt"
test_only="$listings/test-only-libs.txt"
tmp="$(mktemp -d)"
trap '\''rm -rf "$tmp"'\'' EXIT
fail() { echo "error: $*" >&2; exit 1; }
source "$root/scripts/linux/appimage-exec.sh"

[ -f "$codecs" ] || fail "no $codecs"
[ -f "$test_only" ] || fail "no $test_only; run: bash scripts/linux/linux.sh $arch setup"
mapfile -t globs < <(grep -v "^$" "$codecs" || true)
[ "${#globs[@]}" -gt 0 ] || fail "$codecs is empty"

# Is file name $1 never shipped: listed in excluded-codecs.txt (encumbered
# codecs, and plugins the app cannot use: STOP L1 (h), 2026-12-28) or a
# test-only library?
never_shipped() {
  local g
  for g in "${globs[@]}"; do
    [[ "$1" == $g ]] && return 0
  done
  grep -qxF -- "$1" "$test_only"
}

# Listing of an AppDir ($1) for bundle-guards.sh: every *.so / *.so.* file or symlink
# as "<path relative to the AppDir><TAB><DT_SONAME, empty if none>", sorted.
provides() {
  local p so
  (cd "$1" && find . \( -type f -o -type l \) \( -name "*.so" -o -name "*.so.*" \) | sed "s|^\./||" | LC_ALL=C sort) |
    while IFS= read -r p; do
      so=""
      if [ -f "$1/$p" ] && [ ! -L "$1/$p" ]; then
        so="$(objdump -p "$1/$p" 2>/dev/null | sed -n "s/^[[:space:]]*SONAME[[:space:]]*//p")" || so=""
      fi
      printf "%s\t%s\n" "$p" "$so"
    done
}

# Prints the single file matching $2 in directory $1, or fails.
one() {
  local found
  found="$(find "$1" -maxdepth 1 -type f -name "$2" 2>/dev/null || true)"
  if [ -z "$found" ] || [ "$(printf "%s\n" "$found" | wc -l)" -ne 1 ]; then
    fail "expected exactly one $2 in $1, found: ${found:-none}"
  fi
  printf "%s\n" "$found"
}

stamp() { strings "$1" | grep -o "__TAURI_BUNDLE_TYPE_VAR_[A-Z]*" | sort -u || true; }

# Prints the single Tauri binary (the file carrying a bundle-type stamp) in
# directory $1 after checking its stamp is $2; never a hard-coded name.
tauri_bin() {
  local f s found="" n=0
  while IFS= read -r f; do
    s="$(stamp "$f")"
    [ -n "$s" ] || continue
    n=$((n + 1))
    found="$f"
    [ "$s" = "__TAURI_BUNDLE_TYPE_VAR_$2" ] ||
      fail "$f is stamped \"$(printf "%s" "$s" | tr "\n" " ")\", expected __TAURI_BUNDLE_TYPE_VAR_$2"
  done < <(find "$1" -maxdepth 1 -type f 2>/dev/null)
  [ "$n" -eq 1 ] || fail "expected exactly one stamped binary in $1, found $n"
  printf "%s\n" "$found"
}

# GOTCHA 1: a binary left stamped by an earlier failed run makes every
# package ship _APP, so force a relink.
rm -f "$profile/memlore" "$profile"/deps/memlore-*
# GOTCHA 2: packages from an older version would pass the checks below.
rm -rf "$bundle_dir/appimage" "$bundle_dir/deb"

# Plugin filter (first layer): linuxdeploy copies every plugin of
# GSTREAMER_PLUGINS_DIR and deploys its closure, so stage only the plugins the
# bundle may ship; a left-out plugin never drags its libraries in. A plugin of
# any other package (or of none) came from another project: skipped too.
stage="$tmp/gstreamer-1.0"
mkdir "$stage"
left_out=""
for p in "/usr/lib/$arch-linux-gnu/gstreamer-1.0"/*; do
  [ -f "$p" ] || continue
  if never_shipped "${p##*/}"; then
    left_out="$left_out ${p##*/}"
    continue
  fi
  owner="$(dpkg -S "$p" 2>/dev/null | sed "s/:.*//" || true)"
  case " $plugin_packages " in
    *" ${owner:-none} "*) ln -s "$p" "$stage/${p##*/}" ;;
    *) echo "==> skipped foreign plugin: ${p##*/} (${owner:-no package})" ;;
  esac
done
echo "==> GStreamer plugins: $(find "$stage" -mindepth 1 | wc -l) staged; left out:${left_out:- none}"
echo "staged plugins: $(cd "$stage" && find . -mindepth 1 | sed "s|^\./||" | LC_ALL=C sort | tr "\n" " ")"
# A needed plugin lost by the filter (a failing dpkg -S) must fail here: the
# allow-list compare of bundle-guards.sh only sees extra files.
[ -n "$(find "$stage" -mindepth 1 -print -quit)" ] || fail "no GStreamer plugin was staged"
allowlist="$root/scripts/linux/appdir-usrlib-$arch.txt"
if [ "$write_allowlist" != 1 ] && [ -f "$allowlist" ]; then
  grep -q "^usr/lib/gstreamer-1.0/" "$allowlist" ||
    fail "$allowlist names no GStreamer plugin (usr/lib/gstreamer-1.0/), so the staging guard cannot check anything"
  missing=""
  while IFS= read -r p; do
    [ -e "$stage/${p##*/}" ] || missing="$missing ${p##*/}"
  done < <(grep "^usr/lib/gstreamer-1.0/" "$allowlist" || true)
  [ -z "$missing" ] || fail "GStreamer plugins of $allowlist not staged:$missing
(a plugin left out on purpose, through excluded-codecs.txt or as test-only, while its line is still in the allow-list needs a deliberate dev write run, reviewed by a human: MEMLORE_WRITE_APPDIR_ALLOWLIST=1 bash scripts/linux/linux.sh $arch bundle --mode dev)"
fi

set -- --target "$triple" --bundles appimage,deb
release_config="{\"build\":{\"beforeBuildCommand\":\"\"},\"bundle\":{\"createUpdaterArtifacts\":false}}"
case "$mode" in
  dev) set -- --debug "$@" --config tauri.dev.conf.json --config "{\"build\":{\"beforeBuildCommand\":\"\"}}" ;;
  rc) set -- "$@" --config "$release_config" ;;
  update-test)
    set -- "$@" --config "$release_config" \
      --config "{\"version\":\"$version\",\"plugins\":{\"updater\":{\"dangerousInsecureTransportProtocol\":true}}}"
    ;;
  *) fail "unknown mode $mode" ;;
esac
# Only update-test carries the fixed loopback endpoint, set here, never by the caller.
if [ "$mode" = update-test ]; then
  export MEMLORE_UPDATE_ENDPOINT_TEST="$endpoint"
else
  unset MEMLORE_UPDATE_ENDPOINT_TEST
fi

# Fills directory $1 with the tools of this arch, under the names the bundler
# looks for, from pristine copies kept under their SHA256 and hashed on every
# call. A missing copy is downloaded; one that does not match its pin is deleted
# and fails the run, and so does a tool without a pin.
# linuxdeploy loses its AppImage marker because the bundler zeroes it anyway; the
# amd64 VM cannot execute the appimage plugin with it (appimage-exec.sh).
verify_tools() {
  local pristine="$XDG_CACHE_HOME/appimage-tools" tool sha url file got
  rm -rf "$1"
  mkdir -p "$1" "$pristine"
  for tool in "AppRun-$arch" "linuxdeploy-$arch.AppImage" "linuxdeploy-plugin-appimage-$arch.AppImage" \
    linuxdeploy-plugin-gtk.sh linuxdeploy-plugin-gstreamer.sh "runtime-$arch"; do
    sha="" url=""
    read -r sha url < <(grep "/$tool\$" <<<"$tool_pins") || true
    [[ "$sha" =~ ^[0-9a-f]{64}$ && "$url" == https://* ]] ||
      fail "AppImage build tool $tool has no URL + SHA256 pin (APPIMAGE_TOOL_PINS in linux.sh)"
    file="$pristine/$sha-$tool"
    if [ ! -f "$file" ]; then
      curl --proto "=https" --tlsv1.2 -sSfL -o "$file.part" "$url" || fail "downloading $url failed"
      mv "$file.part" "$file"
    fi
    got="$(sha256sum <"$file" | cut -d " " -f 1)"
    if [ "$got" != "$sha" ]; then
      rm -f "$file"
      fail "AppImage build tool $tool has SHA256 $got, pinned $sha ($url); deleted $file"
    fi
    # The bundler names the appimage plugin without the arch.
    file="$1/${tool/-appimage-$arch/-appimage}"
    cp "$pristine/$sha-$tool" "$file"
    chmod 770 "$file"
    case "$tool" in
      "linuxdeploy-$arch.AppImage" | linuxdeploy-plugin-appimage-x86_64.AppImage) zero_appimage_marker "$file" ;;
    esac
  done
}

# Fails unless AppImage $1 starts with the pinned runtime. appimagetool copies the
# runtime there and then writes only its .digest_md5 section (an MD5 of the
# AppImage), so the comparison ignores those bytes. The .upd_info, .sha256_sig
# and .sig_key sections must stay as pinned: they are written only for update
# information or a signature, and nothing here asks for either.
check_runtime() {
  local runtime="$LDAI_RUNTIME_FILE" header="$tmp/header" off="" len="" rc=0
  read -r off len < <(readelf -SW "$runtime" |
    sed -n "s/^.* \.digest_md5  *PROGBITS  *[0-9a-f]*  *\([0-9a-f]*\)  *\([0-9a-f]*\) .*/\1 \2/p") || true
  [ -n "$off" ] && [ -n "$len" ] || fail "readelf finds no .digest_md5 section in $runtime"
  off=$((16#$off)) len=$((16#$len))
  head -c "$(stat -c %s "$runtime")" "$1" >"$header" || fail "could not read the header of $1"
  dd if="$runtime" of="$header" bs=1 skip="$off" seek="$off" count="$len" conv=notrunc status=none
  cmp "$runtime" "$header" || rc=$?
  case "$rc" in
    0) ;;
    1) fail "$1 does not start with the pinned AppImage runtime $runtime" ;;
    *) fail "could not compare the header of $1 with $runtime (cmp exit $rc)" ;;
  esac
}

# The bundler downloads only what its cache lacks. LDAI_RUNTIME_FILE makes the
# appimage plugin use this runtime instead of downloading one, here and in the
# repack below.
tools="$XDG_CACHE_HOME/tauri"
plugin="$tools/linuxdeploy-plugin-appimage.AppImage"
export LDAI_RUNTIME_FILE="$tools/runtime-$arch"
verify_tools "$tools"

echo "==> cargo tauri build $profile_name --target $triple ($mode)"
(
  cd src-tauri
  GSTREAMER_PLUGINS_DIR="$stage" cargo tauri build "$@" -- --locked
) 2>&1 | tee "$tmp/build.out"
if grep -q "Failed to add bundler type" "$tmp/build.out"; then
  fail "the bundler could not stamp the binary (\"Failed to add bundler type\")"
fi
# A tool the bundler replaced, added or removed fails here, before the repack.
verify_tools "$tmp/tools"
diff -r "$tmp/tools" "$tools" || fail "the AppImage build tools in $tools changed during the build"
# The cache was complete, so a download means a tool that is not pinned here. The
# bundler logs "Downloading <URL>"; the "Downloading crates" of cargo has no URL.
if grep -E "Downloading.*https?://" "$tmp/build.out"; then
  fail "the bundler downloaded a tool itself (the lines above): pin it in APPIMAGE_TOOL_PINS"
fi

appimage="$(one "$bundle_dir/appimage" "*.AppImage")"
deb="$(one "$bundle_dir/deb" "*.deb")"
for f in "$appimage" "$deb"; do
  case "$(basename "$f")" in
    *"_${version}_"*) ;;
    *) fail "$f does not carry the expected version $version" ;;
  esac
done

# GOTCHA 3: drop the bundled jammy libwayland-* (they clash with a newer
# host mesa: blank webview, EGL_BAD_PARAMETER) and repack over the same name.
# The same repack prunes every excluded codec and test-only library (second layer).
echo "==> repacking $appimage without libwayland-*, excluded codecs and test-only libraries"
mkdir "$tmp/repack"
# Extracting runs the AppImage, so its header is checked first.
check_runtime "$appimage"
(cd "$tmp/repack" && extract_appimage "$appimage" "$arch")
provides "$tmp/repack/squashfs-root" >"$listings/appdir-before-$mode-$arch.txt"
rm -f "$tmp"/repack/squashfs-root/usr/lib/libwayland-*
pruned=""
while IFS= read -r -d "" f; do
  if never_shipped "${f##*/}"; then
    rm -f "$f"
    pruned="$pruned ${f#"$tmp/repack/squashfs-root/"}"
  fi
done < <(find "$tmp/repack/squashfs-root" ! -type d -print0)
echo "==> repack prune (codecs, test-only):${pruned:- nothing to prune}"
# The opener plugin starts this xdg-open with the AppImage environment, and the
# host tools it calls (gio) then load the older bundled libraries and fail. So it
# first applies the rule of src-tauri/src/child_env.rs, with shell builtins only;
# change both together. The names are the ones AppRun and its hooks set.
xdg_open=usr/bin/xdg-open
cat >"$tmp/xdg-open-prologue" <<"EOF"
# memlore: from here on the environment of the host, not of the AppImage.
memlore_appdir="${APPDIR-}"
memlore_appdir="${memlore_appdir%/}"
if [ -n "$memlore_appdir" ]; then
  for memlore_name in LD_LIBRARY_PATH PATH XDG_DATA_DIRS \
    GTK_PATH GTK_DATA_PREFIX GTK_EXE_PREFIX GTK_IM_MODULE_FILE \
    GDK_PIXBUF_MODULE_FILE GDK_PIXBUF_MODULEDIR GSETTINGS_SCHEMA_DIR \
    GI_TYPELIB_PATH GIO_MODULE_DIR GIO_EXTRA_MODULES \
    GST_PLUGIN_PATH GST_PLUGIN_PATH_1_0 GST_PLUGIN_SYSTEM_PATH GST_PLUGIN_SYSTEM_PATH_1_0 \
    GST_PLUGIN_SCANNER GST_PLUGIN_SCANNER_1_0 GST_PTP_HELPER GST_PTP_HELPER_1_0 \
    PYTHONPATH PYTHONHOME PERLLIB QT_PLUGIN_PATH; do
    eval "memlore_rest=\${$memlore_name-}:"
    memlore_kept=
    while [ -n "$memlore_rest" ]; do
      memlore_entry="${memlore_rest%%:*}"
      memlore_rest="${memlore_rest#*:}"
      case "$memlore_entry" in
        "" | "$memlore_appdir" | "$memlore_appdir"/* | .mount_* | */.mount_*) continue ;;
        /*) ;;
        *) case "$memlore_name" in LD_LIBRARY_PATH | PATH) continue ;; esac ;;
      esac
      memlore_kept="${memlore_kept:+$memlore_kept:}$memlore_entry"
    done
    if [ -n "$memlore_kept" ]; then
      eval "$memlore_name=\$memlore_kept"
    else
      unset "$memlore_name"
    fi
  done
  case "${GST_REGISTRY_1_0-}" in
    */gstreamer-registry.*) unset GST_REGISTRY_1_0 ;;
  esac
  unset APPIMAGE APPDIR ARGV0 OWD GDK_BACKEND GTK_THEME \
    GST_REGISTRY_REUSE_PLUGIN_SCANNER PYTHONDONTWRITEBYTECODE
fi
EOF
[ "$(head -n 1 "$tmp/repack/squashfs-root/$xdg_open")" = "#!/bin/sh" ] ||
  fail "the AppImage has no $xdg_open that starts with #!/bin/sh"
sed -i "1r $tmp/xdg-open-prologue" "$tmp/repack/squashfs-root/$xdg_open"
# The GStreamer hook of AppRun needs APPDIR, which only the AppImage runtime
# sets: an extracted AppImage would look for gst-plugin-scanner in /usr/lib,
# and GStreamer would then load every plugin inside the app process.
apprun="$tmp/repack/squashfs-root/AppRun"
grep -q "^this_dir=" "$apprun" || fail "the AppRun of the AppImage sets no this_dir"
sed -i "/^this_dir=/a export APPDIR=\"\${APPDIR:-\$this_dir}\"" "$apprun"
chmod -R a+rX "$tmp/repack/squashfs-root"
rm -f "$appimage"
(
  cd "$tmp/repack" &&
    OUTPUT="$appimage" ARCH="$arch" APPIMAGE_EXTRACT_AND_RUN=1 \
      "$plugin" --appimage-extract-and-run --appdir squashfs-root
) 2>&1 || fail "AppImage repack failed"
[ -f "$appimage" ] || fail "the repack wrote no $appimage"

echo "==> checking the packages"
check_runtime "$appimage"
# release-linux.sh needs this exact line, once, in the log.
echo "==> AppImage build tools verified (URL + SHA256)"
mkdir "$tmp/check-appimage" "$tmp/check-deb"
(cd "$tmp/check-appimage" && extract_appimage "$appimage" "$arch")
provides "$tmp/check-appimage/squashfs-root" >"$listings/appdir-after-$mode-$arch.txt"
(cd "$tmp/check-appimage/squashfs-root" && find usr/lib ! -type d | LC_ALL=C sort) \
  >"$listings/appdir-usrlib-$mode-$arch.txt"
echo "==> listings: $listings/appdir-{before,after,usrlib}-$mode-$arch.txt"
wayland="$(find "$tmp/check-appimage/squashfs-root" -name "libwayland-client*.so*" ! -type d)"
[ -z "$wayland" ] || fail "the AppImage still bundles: $wayland"
sed -n "2,$(($(wc -l <"$tmp/xdg-open-prologue") + 1))p" "$tmp/check-appimage/squashfs-root/$xdg_open" |
  cmp -s - "$tmp/xdg-open-prologue" ||
  fail "$xdg_open of the AppImage does not start with the host environment prologue"
app_bin="$(tauri_bin "$tmp/check-appimage/squashfs-root/usr/bin" APP)"

dpkg-deb -x "$deb" "$tmp/check-deb"
deb_bin="$(tauri_bin "$tmp/check-deb/usr/bin" DEB)"

# Identity: the mode productName, package and binary (dev: the dev overlay).
[ "$(dpkg-deb -f "$deb" Package)" = "$package" ] ||
  fail "the .deb package is $(dpkg-deb -f "$deb" Package), expected $package ($mode)"
desktop="$(one "$tmp/check-deb/usr/share/applications" "*.desktop")"
grep -qxF "Name=$product" "$desktop" ||
  fail "the .deb desktop entry does not name $product: $(grep -m1 "^Name=" "$desktop" || true)"
bin_name="$(basename "$deb_bin")"
exec_line="$(grep -m1 "^Exec=" "$desktop" || true)"
case "$exec_line" in
  *"$bin_name"*) ;;
  *) fail "the .deb desktop entry runs \"$exec_line\", not its binary $bin_name" ;;
esac
echo "==> stamps: AppImage $(basename "$app_bin") _APP, deb $bin_name _DEB; no libwayland-client"
echo "==> identity: package $(dpkg-deb -f "$deb" Package) $(dpkg-deb -f "$deb" Version), Name=$product, Exec runs $bin_name"

set -- "$bundle_dir"
[ "$mode" != update-test ] || set -- "$@" --update-test
[ "$mode" != rc ] || set -- "$@" --release
[ "$write_allowlist" != 1 ] || set -- "$@" --write-allowlist
echo "==> bundle-guards.sh $*"
MEMLORE_GUARD_VERSION="$version" MEMLORE_GUARD_DEB_DEPENDS="$deb_depends" MEMLORE_GUARD_LISTINGS="$listings" \
  MEMLORE_GUARD_ARCH="$arch" bash "$root/scripts/linux/bundle-guards.sh" "$@"
'

# Headless launch smoke of a guarded dev AppImage ($1), x86_64 only (Linux plan
# 1.4): only the dev identity is ever launched in a build VM. Up at 10 s with no
# "panicked at" and no "External plugin loader failed" passes; anything else
# fails and prints the output tail.
# shellcheck disable=SC2016 # expanded inside the VM
HEADLESS_SCRIPT='
appimage="$1"
source "$root/scripts/linux/appimage-exec.sh"
smoke="$(mktemp -d)"
trap '\''rm -rf "$smoke"'\'' EXIT
(cd "$smoke" && extract_appimage "$appimage" x86_64)
mkdir "$smoke/config" "$smoke/data" "$smoke/cache"
# Its own session, so the kill reaches xvfb-run, Xvfb, the app and its WebKit
# children; no inherited stdio, so no survivor can hold the exec pipe open.
(
  cd "$smoke" &&
    exec setsid xvfb-run -a env HOME="$smoke" XDG_CONFIG_HOME="$smoke/config" XDG_DATA_HOME="$smoke/data" \
      XDG_CACHE_HOME="$smoke/cache" DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent/memlore-test-bus \
      squashfs-root/AppRun
) </dev/null >"$smoke/out.log" 2>&1 &
pid=$!
sleep 10
# A process that exited is a zombie until reaped: kill -0 would still succeed.
case "$(ps -o stat= -p "$pid" || true)" in "" | Z*) up=0 ;; *) up=1 ;; esac
for sig in TERM KILL; do
  pkill "-$sig" -s "$pid" || true
  pkill "-$sig" -f "$smoke/squashfs-root" || true
  sleep 2
done
wait "$pid" 2>/dev/null || true
left="$(ps -o pid=,args= -s "$pid" || true; pgrep -af "$smoke/squashfs-root" || true)"
# No `exit 0` on success: the status of the if below is the status of the script.
# "External plugin loader failed": gst-plugin-scanner did not start, so the
# plugins were loaded inside the app process (the AppRun lost its APPDIR line).
if [ "$up" = 1 ] && [ -z "$left" ] &&
  ! grep -q -e "panicked at" -e "External plugin loader failed" "$smoke/out.log"; then
  echo "headless launch: up after 10 s, no panic"
else
  [ "$up" = 1 ] || echo "headless launch: FAILED, the app was not running at 10 s"
  ! grep -q "panicked at" "$smoke/out.log" || echo "headless launch: FAILED, its output has \"panicked at\""
  ! grep -q "External plugin loader failed" "$smoke/out.log" ||
    echo "headless launch: FAILED, gst-plugin-scanner did not start (\"External plugin loader failed\")"
  [ -z "$left" ] || echo "headless launch: FAILED, processes left after the kill: $left"
  echo "headless launch: output tail:"
  tail -n 40 "$smoke/out.log" | sed "s/^/headless launch: | /"
  exit 1
fi
'

# Prints the single file matching $2 in directory $1 (on the Mac), or dies.
one_mac() {
  local found
  found="$(find "$1" -maxdepth 1 -type f -name "$2" 2>/dev/null || true)"
  if [ -z "$found" ] || [ "$(printf '%s\n' "$found" | wc -l)" -ne 1 ]; then
    die "expected exactly one $2 in \"$1\", found: ${found:-none}"
  fi
  printf '%s\n' "$found"
}

json_field() {
  python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))[sys.argv[2]])' "$1" "$2"
}

do_bundle() {
  # Every mode: the update-test endpoint never comes from the caller.
  [ -z "${MEMLORE_UPDATE_ENDPOINT_TEST+x}" ] ||
    die "MEMLORE_UPDATE_ENDPOINT_TEST is set in this environment; bundle never takes it from the caller, in any mode (update-test sets its fixed loopback endpoint inside the VM): unset it"
  # rc/update-test: all four compile-time secrets set and non-empty, else
  # build.rs would bake in the repo-root dotenv's dev values. Names only.
  local name missing=0 any=0
  for name in "${SECRET_NAMES[@]}"; do
    if [ -n "${!name:-}" ]; then any=1; fi
    if [ "$mode" != dev ]; then
      if [ -n "${!name:-}" ]; then
        echo "==> secret $name: set"
      else
        echo "==> secret $name: unset"
        missing=1
      fi
    fi
  done
  [ "$missing" = 0 ] ||
    die "bundle --mode $mode needs all four compile-time secrets (${SECRET_NAMES[*]}) set and non-empty in the caller's environment; nothing was built"
  local write_allowlist=0
  if [ "${MEMLORE_WRITE_APPDIR_ALLOWLIST:-}" = 1 ]; then
    [ "$mode" = dev ] || die "MEMLORE_WRITE_APPDIR_ALLOWLIST=1 is for --mode dev only; $mode bundles only compare"
    write_allowlist=1
  fi

  local triple="$arch-unknown-linux-gnu" version product package profile_name deb_depends pnpm_script
  version="$(json_field src-tauri/tauri.conf.json version)"
  [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] ||
    die "unexpected version '$version' in src-tauri/tauri.conf.json"
  if [ "$mode" = dev ]; then
    product="$(json_field src-tauri/tauri.dev.conf.json productName)"
    profile_name=debug
    pnpm_script=build:debug
  else
    product="$(json_field src-tauri/tauri.conf.json productName)"
    profile_name=release
    pnpm_script=build
  fi
  [ "$mode" != update-test ] || version="$app_version"
  [ -n "$product" ] || die "no productName for --mode $mode"
  package="$(printf '%s' "$product" | tr '[:upper:]' '[:lower:]' | tr ' ' '-')"
  deb_depends="$(python3 -I -c 'import json, sys; print(", ".join(json.load(open(sys.argv[1]))["bundle"]["linux"]["deb"]["depends"]))' src-tauri/tauri.linux.conf.json)" ||
    die "no bundle.linux.deb.depends in src-tauri/tauri.linux.conf.json"
  [ -z "$out" ] || [ ! -e "$out" ] || [ -d "$out" ] || die "--out \"$out\" is not a directory"

  start_log bundle
  # pnpm never runs in a VM; the bundle uses this Mac-built dist/.
  say "==> pnpm $pnpm_script (on the Mac)"
  if ! pnpm "$pnpm_script" >>"$log" 2>&1; then
    tail -n 40 "$log" >&2
    die "pnpm $pnpm_script failed (its output tail is above)"
  fi
  [ -f dist/index.html ] || die "no \"$root/dist/index.html\" after pnpm $pnpm_script"

  # Stage 2: the VM.
  vm_preflight
  require_setup cargo-tauri
  # shellcheck disable=SC2016 # expanded inside the VM
  as_root '[ -f "$1" ] || { echo "error: no $1; run: bash scripts/linux/linux.sh $2 setup" >&2; exit 1; }' \
    "$VM_BASE/listings/test-only-libs.txt" "$arch" || die "$role_name has no test-only library listing"
  sync_src

  local args=("$triple" "$arch" "$version" "$product" "$package" "$mode" "$deb_depends" "$UPDATE_TEST_ENDPOINT" "$write_allowlist" "$GSTREAMER_PLUGIN_PACKAGES" "$APPIMAGE_TOOL_PINS")
  local brc=0
  if [ "$mode" = dev ] && [ "$any" = 0 ]; then
    # Dev convenience: none of the four is set here, so load just those names
    # from the Mac's repo-root dotenv (parsed, never sourced; names only).
    say "==> dev: no compile-time secret set; loading them by name from the repo-root dotenv"
    (
      local secrets_out rc=0
      secrets_out="$(mktemp)" || exit 1
      # shellcheck disable=SC1091 # a tracked helper; not followed here
      source "$root/.coding-friend/skills/cf-ship-custom/scripts/_release-materials.sh" || exit 1
      REPO_ROOT="$(git rev-parse --show-toplevel)" || exit 1
      MEMLORE_RELEASE_SECRETS="$REPO_ROOT/.env" load_release_secrets --optional "${SECRET_NAMES[@]}" \
        >"$secrets_out" 2>&1 || rc=$?
      tee -a "$log" <"$secrets_out"
      rm -f "$secrets_out"
      [ "$rc" = 0 ] || exit 1
      forward_secrets || exit 1
      run_logged in_machine "$BUNDLE_SCRIPT" "${args[@]}"
    ) || brc=$?
  else
    forward_secrets
    if [ "$mode" != dev ]; then
      # The four reached the VM by name; never a value in the output.
      # shellcheck disable=SC2016 # expanded inside the VM
      in_machine '
        for n in "$@"; do
          if [ -n "${!n:-}" ]; then echo "==> $n: present"; else echo "error: $n did not reach the VM" >&2; exit 1; fi
        done
      ' "${SECRET_NAMES[@]}" 2>&1 | tee -a "$log" || die "a compile-time secret did not reach $role_name; nothing was built"
    fi
    run_logged in_machine "$BUNDLE_SCRIPT" "${args[@]}" || brc=$?
  fi

  # The listings come out always, also after a failed bundle.
  local listings_ok=1
  "${VMPAL[@]}" cp "$vm:$VM_BASE/listings/." "$M/listings/" >/dev/null || listings_ok=0
  if [ "$brc" != 0 ]; then
    [ "$listings_ok" = 1 ] || echo "warning: copying the listings out of $role_name failed too" >&2
    die "bundle failed in $role_name; full log: \"$log\"; listings: \"$M/listings\""
  fi
  [ "$listings_ok" = 1 ] || die "copying the listings out of $role_name failed"
  say "==> listings copied to \"$M/listings\""

  # The packages come out by cp, each checked by sha256 in the VM and on the Mac.
  local bundle_dir="$M/bundle/$profile_name" appimage deb vm_appimage="" sums kind hash path dest got
  # shellcheck disable=SC2016 # expanded inside the VM
  sums="$(as_root '
    for kind in appimage deb; do
      case "$kind" in appimage) pat="*.AppImage" ;; deb) pat="*.deb" ;; esac
      found="$(find "$1/$kind" -maxdepth 1 -type f -name "$pat")"
      if [ -z "$found" ] || [ "$(printf "%s\n" "$found" | wc -l)" -ne 1 ]; then
        echo "error: expected exactly one $pat in $1/$kind, found: ${found:-none}" >&2
        exit 1
      fi
      printf "%s\t%s\t%s\n" "$kind" "$(sha256sum <"$found" | cut -d " " -f 1)" "$found"
    done
  ' "$VM_BASE/target/$triple/$profile_name/bundle")" || die "no single AppImage and .deb in $role_name"
  rm -rf "$bundle_dir"
  mkdir -p "$bundle_dir/appimage" "$bundle_dir/deb"
  while IFS=$'\t' read -r kind hash path; do
    # The VM prints these lines; only the two known kinds and their file
    # suffixes may name a path on the Mac.
    case "$kind:${path##*/}" in
      appimage:?*.AppImage | deb:?*.deb) ;;
      *) die "unexpected package line from $role_name: kind \"$kind\", file \"${path##*/}\"" ;;
    esac
    [[ "$hash" =~ ^[0-9a-f]{64}$ ]] || die "bad sha256 line from $role_name for $kind"
    dest="$bundle_dir/$kind/${path##*/}"
    "${VMPAL[@]}" cp "$vm:$path" "$dest" </dev/null >/dev/null || die "copying \"$path\" out of $role_name failed"
    got="$(shasum -a 256 "$dest")"
    got="${got%% *}"
    [ "$got" = "$hash" ] || die "sha256 of \"$dest\" is $got on the Mac, $hash in $role_name"
    say "==> copied out $kind: \"$dest\" (sha256 $hash, equal in the VM and on the Mac)"
    [ "$kind" != appimage ] || vm_appimage="$path"
  done <<<"$sums"
  appimage="$(one_mac "$bundle_dir/appimage" '*.AppImage')"
  deb="$(one_mac "$bundle_dir/deb" '*.deb')"
  if [ "$write_allowlist" = 1 ]; then
    "${VMPAL[@]}" cp "$vm:$VM_BASE/src/scripts/linux/appdir-usrlib-$arch.txt" \
      "$root/scripts/linux/appdir-usrlib-$arch.txt" >/dev/null ||
      die "copying the written allow-list out of $role_name failed"
    say "==> allow-list written: \"$root/scripts/linux/appdir-usrlib-$arch.txt\""
  fi
  if [ "$mode" = dev ] && [ "$arch" = x86_64 ]; then
    # Unfiltered: the result line and a failure's output tail must reach the terminal.
    say "==> headless launch smoke (dev $arch, xvfb-run, 10 s)"
    in_machine "$HEADLESS_SCRIPT" "$vm_appimage" 2>&1 | tee -a "$log" ||
      die "headless launch failed in $role_name; full log: \"$log\""
  fi
  vm_finish
  if [ -n "$out" ]; then
    mkdir -p "$out"
    # A rerun overwrites its own packages; other packages there (another
    # version or arch) would break "exactly one of each", and are not ours to delete.
    local f others=""
    while IFS= read -r f; do
      case "$(basename "$f")" in
        "$(basename "$appimage")" | "$(basename "$deb")") ;;
        *) others="$others \"$f\"" ;;
      esac
    done < <(find "$out" -maxdepth 1 \( -name '*.AppImage' -o -name '*.deb' \))
    [ -z "$others" ] || die "--out \"$out\" already holds other packages:$others; remove them or pass a new directory"
    cp "$appimage" "$deb" "$out/"
    appimage="$out/$(basename "$appimage")"
    deb="$out/$(basename "$deb")"
    (cd "$out" && shasum -a 256 "$(basename "$appimage")" "$(basename "$deb")" >SHA256SUMS)
    say "SHA256SUMS: \"$out/SHA256SUMS\""
  fi
  say "AppImage: \"$appimage\""
  say "deb: \"$deb\""
  say "LINUX OK bundle $arch"
}

case "$sub" in
  setup) do_setup ;;
  check) do_check ;;
  test) do_test ;;
  test-keyring) do_test_keyring ;;
  test-media) do_test_media ;;
  test-speech) do_test_speech ;;
  sweep) do_sweep ;;
  bundle) do_bundle ;;
esac
