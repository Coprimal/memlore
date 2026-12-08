#!/usr/bin/env bash
#
# Build and test Memlore for Linux in the OrbStack Linux machines, driven from
# this Mac with `orb`. Each arch has its own isolated Ubuntu 22.04 machine that
# mounts only the checkouts and the SSD build folder, at the same paths:
#
#   aarch64 -> machine memlore-arm64, SSD folder /Volumes/Thi2TB/orbstack/memlore/arm64
#   x86_64  -> machine memlore-amd64, SSD folder /Volumes/Thi2TB/orbstack/memlore/amd64
#
# The interface is defined in the plan README
# (docs/plans/2026-12-03-desktop-cross-platform-foundation/README.md,
# "Linux build host: two OrbStack machines").
#
# Every subcommand prints `LINUX OK <subcommand> <arch>` as its last line on
# success and exits non-zero otherwise. pnpm/node never run inside a machine:
# node_modules belongs to the Mac. No in-machine command sources the repo-root
# dotenv file. Only check/test/bundle forward environment variables: the
# compile-time secret names in SECRET_NAMES that are set here, by name through
# ORBENV (never a value in argv or output). Every cargo build/check/clippy/test
# call passes --locked and --manifest-path src-tauri/Cargo.toml (or runs from
# src-tauri): the prologue cds to the checkout root, which has no Cargo.toml.
set -euo pipefail
# An inherited ORBENV would forward arbitrary variables into every orb call.
unset ORBENV

# Keep equal to the Mac's Rust toolchain (`rustc -V`).
RUST_TOOLCHAIN="1.99.0"
# Pinned cargo-sweep (crates.io latest when this was written).
CARGO_SWEEP_VERSION="0.8.0"
SSD_VOLUME="/Volumes/Thi2TB"
SSD_BASE="$SSD_VOLUME/orbstack/memlore"
# The single apt list; the Linux plan extends it. Bundle-time packages
# (Linux plan 1.3): gstreamer1.0-plugins-good/-bad (h264parse), libfuse2, and
# binutils (strings/objdump for bundle-guards.sh); `file` and `xdg-utils` are
# already listed. xvfb (Linux plan 1.4): the x86_64 dev bundle's headless launch.
APT_PACKAGES="build-essential pkg-config curl file git strace xdg-utils perl patchelf libwebkit2gtk-4.1-dev libgtk-3-dev libsoup-3.0-dev libjavascriptcoregtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libdbus-1-dev libssl-dev libxdo-dev libasound2-dev libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev gstreamer1.0-plugins-good gstreamer1.0-plugins-bad libfuse2 binutils xvfb"
# The subset of APT_PACKAGES installed for tests only (keyring, extra codecs,
# libheif). Every `setup` writes the libraries of their closure to
# listings/test-only-libs.txt, which `bundle` keeps out of the AppImage.
TEST_ONLY_PACKAGES=""
# The fixed update-test endpoint, exported inside the machine in
# `bundle --mode update-test` only; never taken from the caller.
UPDATE_TEST_ENDPOINT="http://127.0.0.1:8765/latest.json"
# The only variables a machine ever receives (check/test/bundle), and only the
# ones set in the caller's environment.
SECRET_NAMES=(GDRIVE_CLIENT_ID GDRIVE_CLIENT_SECRET GOOGLE_FONTS_API_KEY MEMLORE_MAPKIT_TOKEN)

usage() {
  cat >&2 <<EOF
usage:
  bash scripts/linux/linux.sh <aarch64|x86_64> setup            # create the machine if missing, apt deps, rustup, tauri-cli, cargo-sweep (idempotent)
  bash scripts/linux/linux.sh <aarch64|x86_64> check            # cargo check --locked --all-targets, then clippy (report-only)
  bash scripts/linux/linux.sh <aarch64|x86_64> test [filter]    # cargo test --locked --workspace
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

[ $# -ge 2 ] || usage
arch="$1"
sub="$2"
shift 2
case "$arch" in
  aarch64) orb_arch=arm64 ;;
  x86_64) orb_arch=amd64 ;;
  *) usage ;;
esac
filter=""
mode=""
out=""
app_version=""
case "$sub" in
  setup | check | sweep) [ $# -eq 0 ] || usage ;;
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
  test-keyring | test-media)
    die "subcommand '$sub' is not implemented yet in this script"
    ;;
  *) usage ;;
esac

machine="memlore-$orb_arch"
B="$SSD_BASE/$orb_arch"

# The checkout is the repo that holds this script; the main checkout is the
# main working tree of its repository (differs when run from a worktree).
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
main_checkout="$root"
if common_dir="$(git -C "$root" rev-parse --path-format=absolute --git-common-dir 2>/dev/null)"; then
  main_checkout="$(cd "$(dirname "$common_dir")" && pwd -P)"
fi
cd "$root"

# The `--mount` arguments of `orb create`, used both to create a machine and
# in the hint printed when a checkout is not visible, so they never drift.
mount_args() {
  printf '%s\n' --mount "$root:$root"
  [ "$main_checkout" = "$root" ] || printf '%s\n' --mount "$main_checkout:$main_checkout"
  printf '%s\n' --mount "$SSD_BASE:$SSD_BASE"
}

create_hint() {
  local args=() line
  while IFS= read -r line; do args+=("$line"); done < <(mount_args)
  printf '  mkdir -p %q/{rustup,cargo,target,cache}\n' "$B" >&2
  printf '  orb create --isolated -a %q' "$orb_arch" >&2
  printf ' %q' "${args[@]}" ubuntu:jammy "$machine" >&2
  printf '\n' >&2
}

machine_exists() {
  # Capture first: `orb list -q | grep -q` can fail on SIGPIPE under pipefail.
  local machines
  machines="$(orb list -q)"
  grep -qx "$machine" <<<"$machines"
}

check_visible() {
  if ! orb -m "$machine" test -d "$root/src-tauri"; then
    echo "error: $root is not visible inside $machine." >&2
    echo "An isolated machine sees only its --mount paths, and $machine was created without this checkout." >&2
    echo "Re-creating it with this checkout mounted is the user's call (the SSD toolchains survive). The create command for this checkout:" >&2
    create_hint
    exit 1
  fi
}

# --- preflight ---------------------------------------------------------------
if [ "$sub" = setup ]; then
  # setup creates $SSD_BASE itself; it only needs the volume.
  [ -d "$SSD_VOLUME" ] || die "Thi2TB is not mounted (no $SSD_VOLUME)"
else
  [ -d "$SSD_BASE" ] || die "Thi2TB is not mounted (no $SSD_BASE)"
fi
command -v orb >/dev/null || die "orb not found on PATH (install OrbStack)"
if [ "$sub" != setup ]; then
  machine_exists || die "OrbStack machine $machine does not exist; run: bash scripts/linux/linux.sh $arch setup"
  # setup checks it right after creating (or finding) the machine.
  check_visible
fi

# Prologue of every in-machine user script: $1 is the checkout, $2 the SSD
# arch folder. The rest of the arguments are subcommand-specific.
# shellcheck disable=SC2016 # expanded inside the machine
ENV_PROLOGUE='set -euo pipefail
root="$1"; B="$2"; shift 2
export RUSTUP_HOME="$B/rustup" CARGO_HOME="$B/cargo" CARGO_TARGET_DIR="$B/target" XDG_CACHE_HOME="$B/cache"
export PATH="$CARGO_HOME/bin:$PATH"
cd "$root"
'

# Runs "$ENV_PROLOGUE$1" as the machine's user, with the remaining arguments.
in_machine() {
  local script="$1"
  shift
  orb -m "$machine" bash -lc "$ENV_PROLOGUE$script" memlore-linux "$root" "$B" "$@"
}

# Runs "$1" as root in the machine, with the remaining arguments.
as_root() {
  local script="$1"
  shift
  orb -m "$machine" -u root bash -c "set -euo pipefail
$script" memlore-linux "$@"
}

# --- setup -------------------------------------------------------------------
setup_steps() {
  local cli_pkg="$root/node_modules/@tauri-apps/cli/package.json" cli_version
  [ -f "$cli_pkg" ] || die "no $cli_pkg; run pnpm install on the Mac first"
  cli_version="$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["version"])' "$cli_pkg")"
  [[ "$cli_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] ||
    die "unexpected @tauri-apps/cli version '$cli_version' in $cli_pkg"

  echo "==> 1/9 SSD folders: $B/{rustup,cargo,target,cache} ready"

  echo "==> 2/9 machine $machine"
  if machine_exists; then
    echo "machine $machine already exists (mounts left unchanged)"
  else
    local args=() line
    while IFS= read -r line; do args+=("$line"); done < <(mount_args)
    printf 'creating: orb create --isolated -a %q' "$orb_arch"
    printf ' %q' "${args[@]}" ubuntu:jammy "$machine"
    printf '\n'
    orb create --isolated -a "$orb_arch" "${args[@]}" ubuntu:jammy "$machine"
  fi
  check_visible

  echo "==> 3/9 apt packages"
  # shellcheck disable=SC2016 # expanded inside the machine
  as_root '
    # $1 is the space-separated package list (word splitting intended).
    if dpkg -s $1 >/dev/null 2>&1; then
      echo "apt packages already installed"
    else
      apt-get update -qq
      DEBIAN_FRONTEND=noninteractive apt-get install -y -qq $1
    fi
  ' "$APT_PACKAGES"

  echo "==> 4/9 Rust $RUST_TOOLCHAIN"
  # shellcheck disable=SC2016 # expanded inside the machine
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
  # shellcheck disable=SC2016 # expanded inside the machine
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
  # shellcheck disable=SC2016 # expanded inside the machine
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
  # A machine has no ~/.cargo/config.toml, so the manifest's block is the only one.
  if grep -qx '\[profile\.dev\]' src-tauri/Cargo.toml &&
    grep -qxF '[profile.dev.package."*"]' src-tauri/Cargo.toml; then
    echo "[profile.dev] block present"
  else
    die "src-tauri/Cargo.toml has no [profile.dev] / [profile.dev.package.\"*\"] block (keep it identical to ~/.cargo/config.toml)"
  fi

  echo "==> 8/9 versions"
  # shellcheck disable=SC2016 # expanded inside the machine
  in_machine '
    rustc -V
    cargo -V
    cargo tauri -V
    echo "cargo-sweep $(cargo install --list | sed -n "s/^cargo-sweep v\(.*\):$/\1/p")"
    echo "glibc: $(ldd --version 2>&1 | sed -n 1p)"
    echo "webkit2gtk-4.1 / gstreamer-1.0: $(pkg-config --modversion webkit2gtk-4.1 gstreamer-1.0 | tr "\n" " ")"
  '

  echo "==> 9/9 test-only closure -> $B/listings/test-only-libs.txt"
  local p others=""
  for p in $APT_PACKAGES libwebkit2gtk-4.1-0 libgtk-3-0; do
    case " $TEST_ONLY_PACKAGES " in *" $p "*) ;; *) others="$others $p" ;; esac
  done
  # shellcheck disable=SC2016 # expanded inside the machine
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
  echo "LINUX OK setup $arch"
}

do_setup() {
  mkdir -p "$B/rustup" "$B/cargo" "$B/target" "$B/cache" "$B/listings"
  local log="$B/cache/setup-$arch.log"
  echo "==> $machine setup (full log: $log)"
  # pipefail: a failed step makes the pipeline, and so the script, fail.
  setup_steps 2>&1 | tee "$log"
}

# --- shared by check / test / sweep / bundle ---------------------------------

# setup ran: its toolchain (and the given extra cargo tools) are on the SSD,
# where the machine's $CARGO_HOME/bin is the same path.
require_setup() {
  local tool
  for tool in cargo "$@"; do
    [ -x "$B/cargo/bin/$tool" ] ||
      die "no $tool in \"$B/cargo/bin\"; run: bash scripts/linux/linux.sh $arch setup"
  done
}

# Starts the subcommand's log (on the SSD, the same path on the Mac).
start_log() {
  log="$B/cache/$1-$arch.log"
  : >"$log"
  echo "==> $machine $1 (full log: \"$log\")"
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

# Forwards, by name only, the secrets set in the caller's environment.
forward_secrets() {
  local name names=()
  for name in "${SECRET_NAMES[@]}"; do
    if [ -n "${!name+x}" ]; then
      names+=("$name")
      say "==> secret $name: set"
    else
      say "==> secret $name: unset"
    fi
  done
  if [ ${#names[@]} -gt 0 ]; then
    ORBENV="$(IFS=:; printf '%s' "${names[*]}")"
    export ORBENV
  fi
}

# --- check -------------------------------------------------------------------
do_check() {
  require_setup cargo-clippy
  start_log check
  forward_secrets
  say "==> cargo check --locked --all-targets"
  # shellcheck disable=SC2016 # expanded inside the machine
  run_logged in_machine 'cargo check --locked --all-targets --manifest-path src-tauri/Cargo.toml' ||
    die "cargo check failed in $machine; full log: \"$log\""

  # Report-only: clippy never fails the subcommand.
  local clippy_log="$B/cache/clippy-$arch.log" clippy_rc=0 warnings
  say "==> cargo clippy --locked --all-targets (report-only, log: \"$clippy_log\")"
  # shellcheck disable=SC2016 # expanded inside the machine
  in_machine 'cargo clippy --locked --all-targets --manifest-path src-tauri/Cargo.toml' \
    >"$clippy_log" 2>&1 || clippy_rc=$?
  # Count diagnostics, not cargo's "generated N warnings" summaries.
  warnings="$(grep -E '^warning' "$clippy_log" | grep -cvE 'generated [0-9]+ warnings?' || true)"
  say "==> clippy: ${warnings:-0} warning(s), exit $clippy_rc (report-only)"
  say "LINUX OK check $arch"
}

# --- test --------------------------------------------------------------------
do_test() {
  require_setup
  start_log test
  forward_secrets
  say "==> cargo test --locked --workspace${filter:+ $filter}"
  local rc=0
  # shellcheck disable=SC2016 # expanded inside the machine
  run_logged in_machine '
    filter="$1"
    set -- test --locked --workspace --manifest-path src-tauri/Cargo.toml
    [ -z "$filter" ] || set -- "$@" "$filter"
    cargo "$@"
  ' "$filter" || rc=$?
  # Green means: cargo exit 0, zero warnings, no failed and at least one passed run.
  if [ "$rc" -eq 0 ] &&
    ! grep -q '^warning' "$log" &&
    ! grep -q 'test result: FAILED' "$log" &&
    grep -q 'test result: ok\.' "$log"; then
    say "LINUX OK test $arch"
    return 0
  fi
  die "test is not green in $machine (cargo exit $rc; a ^warning line, a FAILED result or no passed result fails it); full log: \"$log\""
}

# --- sweep -------------------------------------------------------------------
do_sweep() {
  require_setup cargo-sweep
  start_log sweep
  say "==> before: $(du -sh "$B")"
  # cargo-sweep finds the target dir with cargo metadata, so it honours the
  # prologue's CARGO_TARGET_DIR ($B/target). It has no --locked flag.
  # shellcheck disable=SC2016 # expanded inside the machine
  in_machine 'cargo sweep --time 7 src-tauri' 2>&1 | tee -a "$log" ||
    die "cargo sweep failed in $machine; full log: \"$log\""
  say "==> after: $(du -sh "$B")"
  in_machine 'df -h /' 2>&1 | tee -a "$log" || die "df failed in $machine"
  say "LINUX OK sweep $arch"
}

# --- bundle ------------------------------------------------------------------
# In-machine part of `bundle`: $1 target triple, $2 arch, $3 the expected
# version, $4 productName, $5 deb package name, $6 mode (dev|rc|update-test),
# $7 tauri.linux.conf.json's deb depends (", "-joined, for the guards), $8 the
# fixed update-test endpoint, $9 1 to write the usr/lib allow-list (dev only).
# The modes differ only in data: profile dir, cargo args, identity, version.
# shellcheck disable=SC2016 # expanded inside the machine
BUNDLE_SCRIPT='
triple="$1"; arch="$2"; version="$3"; product="$4"; package="$5"; mode="$6"
deb_depends="$7"; endpoint="$8"; write_allowlist="$9"
case "$mode" in dev) profile_name=debug ;; *) profile_name=release ;; esac
profile="$CARGO_TARGET_DIR/$triple/$profile_name"
bundle_dir="$profile/bundle"
listings="$B/listings"
codecs="$root/scripts/linux/excluded-codecs.txt"
test_only="$listings/test-only-libs.txt"
tmp="$(mktemp -d)"
trap '\''rm -rf "$tmp"'\'' EXIT
fail() { echo "error: $*" >&2; exit 1; }

[ -f "$codecs" ] || fail "no $codecs"
[ -f "$test_only" ] || fail "no $test_only; run: bash scripts/linux/linux.sh $arch setup"
mapfile -t globs < <(grep -v "^$" "$codecs" || true)
[ "${#globs[@]}" -gt 0 ] || fail "$codecs is empty"

# Is file name $1 never shipped: an excluded codec or a test-only library?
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
# bundle may ship; a left-out plugin never drags its libraries in.
stage="$tmp/gstreamer-1.0"
mkdir "$stage"
left_out=""
for p in "/usr/lib/$arch-linux-gnu/gstreamer-1.0"/*; do
  [ -f "$p" ] || continue
  if never_shipped "${p##*/}"; then
    left_out="$left_out ${p##*/}"
  else
    ln -s "$p" "$stage/${p##*/}"
  fi
done
echo "==> GStreamer plugins: $(find "$stage" -mindepth 1 | wc -l) staged; left out:${left_out:- none}"
echo "staged plugins: $(cd "$stage" && find . -mindepth 1 | sed "s|^\./||" | LC_ALL=C sort | tr "\n" " ")"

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

echo "==> cargo tauri build $profile_name --target $triple ($mode)"
(
  cd src-tauri
  GSTREAMER_PLUGINS_DIR="$stage" cargo tauri build "$@" -- --locked
) 2>&1 | tee "$tmp/build.out"
if grep -q "Failed to add bundler type" "$tmp/build.out"; then
  fail "the bundler could not stamp the binary (\"Failed to add bundler type\")"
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
plugin="$XDG_CACHE_HOME/tauri/linuxdeploy-plugin-appimage.AppImage"
[ -x "$plugin" ] || fail "no $plugin (the AppImage bundler downloads it)"
echo "==> repacking $appimage without libwayland-*, excluded codecs and test-only libraries"
mkdir "$tmp/repack"
(cd "$tmp/repack" && "$appimage" --appimage-extract >/dev/null)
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
chmod -R a+rX "$tmp/repack/squashfs-root"
rm -f "$appimage"
(
  cd "$tmp/repack" &&
    OUTPUT="$appimage" ARCH="$arch" APPIMAGE_EXTRACT_AND_RUN=1 \
      "$plugin" --appimage-extract-and-run --appdir squashfs-root
) 2>&1 || fail "AppImage repack failed"
[ -f "$appimage" ] || fail "the repack wrote no $appimage"

echo "==> checking the packages"
mkdir "$tmp/check-appimage" "$tmp/check-deb"
(cd "$tmp/check-appimage" && "$appimage" --appimage-extract >/dev/null)
provides "$tmp/check-appimage/squashfs-root" >"$listings/appdir-after-$mode-$arch.txt"
(cd "$tmp/check-appimage/squashfs-root" && find usr/lib ! -type d | LC_ALL=C sort) \
  >"$listings/appdir-usrlib-$mode-$arch.txt"
echo "==> listings: $listings/appdir-{before,after,usrlib}-$mode-$arch.txt"
wayland="$(find "$tmp/check-appimage/squashfs-root" -name "libwayland-client*.so*" ! -type d)"
[ -z "$wayland" ] || fail "the AppImage still bundles: $wayland"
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
[ "$write_allowlist" != 1 ] || set -- "$@" --write-allowlist
echo "==> bundle-guards.sh $*"
MEMLORE_GUARD_VERSION="$version" MEMLORE_GUARD_DEB_DEPENDS="$deb_depends" MEMLORE_GUARD_LISTINGS="$listings" \
  bash "$root/scripts/linux/bundle-guards.sh" "$@"
'

# Headless launch smoke of a guarded dev AppImage ($1), x86_64 only (Linux plan
# 1.4): only the dev identity is ever launched in a machine. Up at 10 s with no
# "panicked at" passes; anything else fails and prints the output tail.
# shellcheck disable=SC2016 # expanded inside the machine
HEADLESS_SCRIPT='
appimage="$1"
smoke="$(mktemp -d)"
trap '\''rm -rf "$smoke"'\'' EXIT
(cd "$smoke" && "$appimage" --appimage-extract >/dev/null)
mkdir "$smoke/config" "$smoke/data" "$smoke/cache"
# Its own session, so the kill reaches xvfb-run, Xvfb, the app and its WebKit
# children; no inherited stdio, so no survivor can hold the orb pipe open.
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
# No `exit 0` on success: in this login shell, `exit` runs ~/.bash_logout,
# whose clear_console turns the status into 1.
if [ "$up" = 1 ] && [ -z "$left" ] && ! grep -q "panicked at" "$smoke/out.log"; then
  echo "headless launch: up after 10 s, no panic"
else
  [ "$up" = 1 ] || echo "headless launch: FAILED, the app was not running at 10 s"
  ! grep -q "panicked at" "$smoke/out.log" || echo "headless launch: FAILED, its output has \"panicked at\""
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
    die "MEMLORE_UPDATE_ENDPOINT_TEST is set in this environment; bundle never takes it from the caller, in any mode (update-test sets its fixed loopback endpoint inside the machine): unset it"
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

  require_setup cargo-tauri
  [ -f "$B/listings/test-only-libs.txt" ] ||
    die "no \"$B/listings/test-only-libs.txt\"; run: bash scripts/linux/linux.sh $arch setup"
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
  # pnpm never runs in a machine; the bundle uses this Mac-built dist/.
  say "==> pnpm $pnpm_script (on the Mac)"
  if ! pnpm "$pnpm_script" >>"$log" 2>&1; then
    tail -n 40 "$log" >&2
    die "pnpm $pnpm_script failed; full log: \"$log\""
  fi
  [ -f dist/index.html ] || die "no \"$root/dist/index.html\" after pnpm $pnpm_script"

  local args=("$triple" "$arch" "$version" "$product" "$package" "$mode" "$deb_depends" "$UPDATE_TEST_ENDPOINT" "$write_allowlist")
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
    ) || die "bundle failed in $machine; full log: \"$log\""
  else
    forward_secrets
    run_logged in_machine "$BUNDLE_SCRIPT" "${args[@]}" ||
      die "bundle failed in $machine; full log: \"$log\""
  fi

  local bundle_dir="$B/target/$triple/$profile_name/bundle" appimage deb
  appimage="$(one_mac "$bundle_dir/appimage" '*.AppImage')"
  deb="$(one_mac "$bundle_dir/deb" '*.deb')"
  if [ "$mode" = dev ] && [ "$arch" = x86_64 ]; then
    # Unfiltered: the result line and a failure's output tail must reach the terminal.
    say "==> headless launch smoke (dev $arch, xvfb-run, 10 s)"
    in_machine "$HEADLESS_SCRIPT" "$appimage" 2>&1 | tee -a "$log" ||
      die "headless launch failed in $machine; full log: \"$log\""
  fi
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
  sweep) do_sweep ;;
  bundle) do_bundle ;;
esac
