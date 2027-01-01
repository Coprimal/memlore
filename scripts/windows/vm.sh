#!/usr/bin/env bash
#
# Windows harness for Memlore. Every Windows binary is cross-built on this Mac
# with cargo-xwin (the Windows targets only: the macOS build is untouched); the
# Windows VM runs the tests, the installers and makeappx (`msix`), and builds
# nothing but the pinned OpenSSL (vm-setup.ps1, Task 1.4). Plan:
# docs/plans/2026-12-03-windows-desktop.
#
#   bash scripts/windows/vm.sh <mode> [--arch arm64|x64] [--ref <git ref>] [--package <crate>] [--pc]
#
#   setup [--mac-only]     Mac toolchains + the Windows VM's half (vm-setup.ps1, OpenSSL for
#                          both arches); --mac-only: the Mac half only, no VM needed
#   selftest               the redaction and test-executable filters and the import check, on fake input
#   check | clippy         cargo xwin check|clippy, lib and bins (no VM)
#   test [--package <c>]   cross-built test executables + fixtures, run in the Windows VM
#   example <name>         cargo xwin build --example <name>, copied to the VM's Downloads
#   build-debug            NSIS setup.exe, dev identity (scripts/tauri.sh --debug)
#   build-rc | build-release   NSIS setup.exe, release profile (app.memlore), release build variables
#   install [<setup.exe>] [--pc]   copy an installer to the VM's (or the x64 test PC's) Downloads
#   msix --arm64 <memlore.exe> --x64 <memlore.exe> --version X.Y.Z.0 --identity-name <name>
#        --publisher <CN=...> --publisher-display-name <name> [--mac-only]
#                          unsigned Store bundle of two built app exes, packed by makeappx in the
#                          VM (builds nothing); --mac-only: only stage the package folders
#   disk                   the Windows VM's free space and the size of C:\Build\Memlore
#
# Success ends with the line `WIN OK <mode> <arch>` (`WIN OK msix`, or `WIN OK msix
# --mac-only`: it has both arches); anything else exits non-zero.
#
# VMs come from the environment only, never from the repo: MEMLORE_WIN_VM (the
# Windows VM) and MEMLORE_WIN_X64_PC (the x64 test PC, `install --pc` only).
# The global CLAUDE.md list "The VMs" has their names.
#
# Build variables. The four compile-time values (SECRET_NAMES) are exported as
# the build's process environment, so build.rs skips its `cargo:rustc-env=`
# lines and option_env! still bakes them in. build-rc / build-release take them
# from load_release_secrets (the release values, never the dev dotenv file);
# the other modes from the main checkout's dev dotenv file. Every cargo and
# tauri output (stdout and stderr) passes through the redaction filter in the
# same pipe; the `test` JSON stream goes only into the test-executable filter.
# Nothing is written to a log, tee'd or traced. Never add `set -x`.
#
# Prebuilt OpenSSL (contract with `setup`, Task 1.4), per triple, in
# $OPENSSL_BASE/<triple>/: include/openssl/, lib/libcrypto.lib, lib/libssl.lib,
# VERSION (the OpenSSL version they were built from, one line) and SHA256SUMS
# (`shasum -a 256 lib/libcrypto.lib lib/libssl.lib` run in that folder). The pin
# is two lines of scripts/windows/vm-setup.ps1:
#   $OpenSslVersion = '<x.y.z>'   (must equal Cargo.lock's openssl-src, 300.5.4+3.5.4 -> 3.5.4)
#   $OpenSslSha256 = '<hex>'      (the source tarball's SHA-256, checked in the VM)
#
# ONNX Runtime on Windows ARM64 (Task 1.6). ort-sys's own aarch64-pc-windows-msvc
# download is a static onnxruntime.lib built for x64, so for that target only
# ort-sys links Microsoft's official win-arm64 release dynamically
# (ORT_LIB_LOCATION + ORT_PREFER_DYNAMIC_LINK, exported in arm64 runs only), and
# onnxruntime.dll ships next to memlore.exe (the arm64 installer's bundle
# resources) and next to the test executables. `setup` fetches the archive into
# $ORT_BASE/<version>/ and checks the pinned SHA-256s below. macOS and Windows
# x64 keep ort-sys's static build. The version must match the ONNX Runtime API
# of the ort-sys in Cargo.lock (ORT_SYS_PIN: 2.0.0-rc.9 builds against 1.20.0).
#
# Visual C++ runtime. A fresh Windows has none, and ONNX Runtime needs it (the
# arm64 onnxruntime.dll, and memlore.exe itself on x64), so its DLLs ship next to
# memlore.exe: in the installers, in the Store packages and next to the test
# executables. `setup` fetches them from Microsoft into $VCRT_BASE/<version>/ and
# checks the pinned SHA-256s below. shipped_dlls has the whole list per arch, and
# check-imports.py refuses a build that imports any other DLL Windows lacks.
#
# Installers land in $OUT_BASE/<mode>-<arch>/, the Store bundle in $OUT_BASE/msix/
# (replaced on each build); MEMLORE_WIN_OUT overrides $OUT_BASE. `msix` leaves the
# package folders in $OUT_BASE/msix/stage/ for validate-bundle.py --expect-stage;
# the caller deletes them.
set -euo pipefail

case "$-" in
  *x*)
    echo "error: refusing to run with xtrace on: it would print the build variables" >&2
    exit 1
    ;;
esac

SECRET_NAMES=(GDRIVE_CLIENT_ID GDRIVE_CLIENT_SECRET GOOGLE_FONTS_API_KEY MEMLORE_MAPKIT_TOKEN)
SSD_VOLUME="/Volumes/Thi2TB"
SSD_BASE="$SSD_VOLUME/cargo-target"
XWIN_CACHE="$SSD_BASE/xwin-cache"
OPENSSL_BASE="$SSD_BASE/memlore-openssl"
REF_BASE="$SSD_BASE/memlore-ref"
OUT_BASE="${MEMLORE_WIN_OUT:-$SSD_BASE/memlore-win-out}"
GUEST_TEST='C:\Build\Memlore\test'
GUEST_MSIX='C:\Build\Memlore\msix'
VMPAL_APP_CLI="/Applications/VMPal.app/Contents/Helpers/VMPalMachine.app/Contents/MacOS/VMPalMachine"
SETUP_HINT="run vm.sh setup first (bash scripts/windows/vm.sh setup --arch <arch>)"
ORT_BASE="$SSD_BASE/memlore-onnxruntime"
ORT_SYS_PIN="2.0.0-rc.9"
ORT_ARM64_VERSION="1.20.0"
ORT_ARM64_NAME="onnxruntime-win-arm64-$ORT_ARM64_VERSION"
ORT_ARM64_URL="https://github.com/microsoft/onnxruntime/releases/download/v$ORT_ARM64_VERSION/$ORT_ARM64_NAME.zip"
# The archive's SHA-256, and its lib/onnxruntime.dll's (byte-identical to
# runtimes/win-arm64/native/onnxruntime.dll in the Microsoft.ML.OnnxRuntime
# 1.20.0 NuGet package; GitHub publishes no digest for this asset).
ORT_ARM64_SHA256="0a8461e3f58867bc5ee16067449a80b6d9dd0cec74fc9733f9cf9a2e62f6122d"
ORT_ARM64_DLL_SHA256="72ba338796de548625703c77efa150c03c098c9967a643a8ba9d3249d0be91b8"
ORT_ARM64_DIR="$ORT_BASE/$ORT_ARM64_VERSION/$ORT_ARM64_NAME"
# The members unpacked (not the 317 MB pdb); SHA256SUMS covers the two libs.
ORT_ARM64_MEMBERS=(lib/onnxruntime.dll lib/onnxruntime.lib LICENSE ThirdPartyNotices.txt VERSION_NUMBER)
# The Visual C++ runtime, both arches: the redistributable DLLs of Visual Studio
# 2022 17.14, the packages Microsoft.VC.14.44.17.14.CRT.Redist.<ARM64|X64>.base in
# the release manifest that https://aka.ms/vs/17/release/channel leads to. The URL
# has the .vsix's SHA-256 in it, and the manifest names the same one.
# The version must not be older than the toolset of what loads the DLLs ("The
# version of the Redistributable installed on the machine must be the same or
# later than the version of the MSVC Build Tools used to create your application",
# https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist):
# onnxruntime.dll 1.20.0 has linker version 14.40, and the xwin cache's CRT, which
# x64 links, is the 14.44 of the same Visual Studio release.
# Raise the pin when Microsoft ships a security update of the runtime: Windows Update does not service app-local copies.
VCRT_BASE="$SSD_BASE/memlore-vcruntime"
VCRT_VERSION="14.44.35211"
VCRT_ARM64_URL="https://download.visualstudio.microsoft.com/download/pr/45d3b8dd-bced-4b37-9974-142f748d710c/fc8f37250188509818258582758a3b704810c77b6d25845486d583ea99d9aa1f/Microsoft.VC.14.44.17.14.CRT.Redist.ARM64.base.vsix"
VCRT_ARM64_SHA256="fc8f37250188509818258582758a3b704810c77b6d25845486d583ea99d9aa1f"
VCRT_X64_URL="https://download.visualstudio.microsoft.com/download/pr/45d3b8dd-bced-4b37-9974-142f748d710c/4aaf54db0bfc9435f7c3660e1a00237a4b556042bfeea64bde44c2e0194e6ee5/Microsoft.VC.14.44.17.14.CRT.Redist.X64.base.vsix"
VCRT_X64_SHA256="4aaf54db0bfc9435f7c3660e1a00237a4b556042bfeea64bde44c2e0194e6ee5"
# The folder in both packages (before <arch>/): the redist folder of that release.
VCRT_MEMBERS="Contents/VC/Redist/MSVC/14.44.35112"
# The DLLs taken from each, as in SHA256SUMS: what onnxruntime.dll (arm64) and
# memlore.exe (x64) import, and what those DLLs import in turn (only x64 has a
# vcruntime140_1.dll to load: the arm64 package's is an x64 file).
VCRT_ARM64_SUMS="045faeab0b5710816ae160ea20dae8495ffc11bb51feca15d22aaf7ff3752cb3  msvcp140.dll
af9dd287c5e5d47186fec391099e140bf9e758245d39c78e94f8cb4ffaada1e5  msvcp140_1.dll
d8a8513921544569837e400d37cc71302819967ae6defa932266a7ecb41dbaf9  vcruntime140.dll"
VCRT_X64_SUMS="0f885b509a685d2bbfa652fed26b5fb31d88fbdab0a978c641d1c7b8aa460aa9  msvcp140.dll
bfad5aef4c63a669e3c140655cdfdf395b6c979b400a447bd5dcb65ed8826c3d  msvcp140_1.dll
d5e4d9a3e835fa679450145d6a7d94e36573a509317111904d9b3712c30d9066  vcruntime140.dll
1f2d41c4aa5db0bc33ebf7b66d72943a817d7ce6cbe880502a9403823633093f  vcruntime140_1.dll"
# makeappx.exe for `msix`, from Microsoft's NuGet package, unpacked in the VM and
# installed nowhere. The SHA-256 is of the .nupkg whose SHA-512 equals packageHash
# in NuGet's catalog entry of this version.
SDK_TOOLS_VERSION="10.0.26100.9457"
SDK_TOOLS_NAME="microsoft.windows.sdk.buildtools.$SDK_TOOLS_VERSION.nupkg"
SDK_TOOLS_URL="https://api.nuget.org/v3-flatcontainer/microsoft.windows.sdk.buildtools/$SDK_TOOLS_VERSION/$SDK_TOOLS_NAME"
SDK_TOOLS_SHA256="4c2e0d85f3490e7f7c065c35b4c47fe913b1bc9627e9711ae349b2cdc7edc791"
SDK_TOOLS_NUPKG="$SSD_BASE/memlore-makeappx/$SDK_TOOLS_VERSION/$SDK_TOOLS_NAME"
# The Windows VMs are ARM64. makeappx.exe loads the two DLLs through the two
# manifests next to it; the .mui holds their error texts.
MAKEAPPX_DIR="bin/10.0.26100.0/arm64"
MAKEAPPX_MEMBERS=(makeappx.exe appxpackaging.dll opcservices.dll en-US/AppxPackaging.dll.mui
  Microsoft.Windows.Build.Appx.AppxPackaging.dll.manifest Microsoft.Windows.Build.Appx.OpcServices.dll.manifest)

usage() {
  sed -n '9,24p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//' >&2
  exit 2
}

die() {
  echo "error: $*" >&2
  exit 1
}

# --- arguments ---------------------------------------------------------------
[ $# -ge 1 ] || usage
mode="$1"
shift
arch=arm64
arch_set=0
ref=""
package=""
pc=0
mac_only=0
msix_arm64="" msix_x64="" msix_version="" msix_name="" msix_publisher="" msix_display=""
positional=()
while [ $# -gt 0 ]; do
  case "$1" in
    -v | -vv | -vvv | --verbose)
      die "refusing $1: cargo's verbose output prints the build environment"
      ;;
    --arch)
      [ $# -ge 2 ] || usage
      arch="$2"
      arch_set=1
      shift 2
      ;;
    --ref)
      [ $# -ge 2 ] && [ -n "$2" ] || usage
      ref="$2"
      shift 2
      ;;
    --package)
      [ $# -ge 2 ] || usage
      package="$2"
      shift 2
      ;;
    --pc)
      pc=1
      shift
      ;;
    --mac-only)
      mac_only=1
      shift
      ;;
    --arm64 | --x64 | --version | --identity-name | --publisher | --publisher-display-name)
      [ "$mode" = msix ] || die "$1 is for msix only"
      [ $# -ge 2 ] && [ -n "$2" ] || usage
      case "$1" in
        --arm64) msix_arm64="$2" ;;
        --x64) msix_x64="$2" ;;
        --version) msix_version="$2" ;;
        --identity-name) msix_name="$2" ;;
        --publisher) msix_publisher="$2" ;;
        --publisher-display-name) msix_display="$2" ;;
      esac
      shift 2
      ;;
    -*) usage ;;
    *)
      positional+=("$1")
      shift
      ;;
  esac
done
[ -z "${CARGO_TERM_VERBOSE+x}" ] ||
  die "refusing CARGO_TERM_VERBOSE: cargo's verbose output prints the build environment (unset it)"

# The x64 test PC takes x64 installers only.
if [ "$pc" -eq 1 ]; then
  [ "$arch_set" -eq 1 ] || arch=x64
  [ "$arch" = x64 ] || die "--pc takes x64 installers only"
fi
case "$arch" in
  arm64) triple=aarch64-pc-windows-msvc ;;
  x64) triple=x86_64-pc-windows-msvc ;;
  *) die "--arch must be arm64 or x64, not '$arch'" ;;
esac

case "$mode" in
  setup | selftest | check | clippy | test | disk | build-debug | build-rc | build-release)
    [ ${#positional[@]} -eq 0 ] || usage
    ;;
  example)
    [ ${#positional[@]} -eq 1 ] || usage
    [[ "${positional[0]}" =~ ^[A-Za-z0-9_-]+$ ]] || die "bad example name '${positional[0]}'"
    ;;
  install)
    [ ${#positional[@]} -le 1 ] || usage
    ;;
  msix)
    [ ${#positional[@]} -eq 0 ] || usage
    [ "$arch_set" -eq 0 ] || die "msix takes no --arch: the bundle has both"
    for value in "$msix_arm64" "$msix_x64" "$msix_version" "$msix_name" "$msix_publisher" "$msix_display"; do
      [ -n "$value" ] || usage
    done
    [[ "$msix_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+\.0$ ]] || die "--version must be X.Y.Z.0, not '$msix_version'"
    ;;
  *) usage ;;
esac
case "$mode" in build-debug | build-rc | build-release) ;; *)
  [ -z "$ref" ] || die "--ref is for build-debug, build-rc and build-release only"
  ;;
esac
if [ -n "$package" ]; then
  [ "$mode" = test ] || die "--package is for test only"
  [[ "$package" =~ ^[A-Za-z0-9_-]+$ ]] || die "bad crate name '$package'"
fi
[ "$pc" -eq 0 ] || [ "$mode" = install ] || die "--pc is for install only"
[ "$mac_only" -eq 0 ] || [ "$mode" = setup ] || [ "$mode" = msix ] || die "--mac-only is for setup and msix only"

# The checkout is the tree that holds this script; the main checkout is the
# main working tree of its repository (differs in a worktree). The gitignored
# dev dotenv file and the release secrets live in the main checkout.
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
common_dir="$(git -C "$root" rev-parse --path-format=absolute --git-common-dir)"
main_checkout="$(cd "$(dirname "$common_dir")" && pwd -P)"
# The repo-root .cargo/config.toml decides the target dir.
unset CARGO_TARGET_DIR

# --- filters (python3 -I; values come from the environment, never argv) ------
# Modes: redact (stdin -> stdout), test-exes <list> (cargo JSON on stdin: the
# test executables and their crate dirs go to <list>, compiler messages and
# non-JSON lines to stdout, everything else is dropped), vm-status vm|pc
# (`vmpal status --json` on stdin), target-dir (`cargo metadata` on stdin),
# appx-manifest <template> <identity name> <publisher> <publisher display name>
# <version> <arch> (the filled manifest to stdout).
# shellcheck disable=SC2016 # Python source, not shell
PY='
import json, os, re, sys
import xml.etree.ElementTree as ET
from xml.sax.saxutils import escape

NAMES = (b"GDRIVE_CLIENT_ID", b"GDRIVE_CLIENT_SECRET", b"GOOGLE_FONTS_API_KEY", b"MEMLORE_MAPKIT_TOKEN")
# An empty value is skipped: replacing "" would put the mark between every byte.
VALUES = sorted({os.environb.get(n, b"") for n in NAMES} - {b""}, key=len, reverse=True)
MARK = b"<redacted>"
# Anywhere in the line: cargo indents a failed build script'"'"'s stdout.
RUSTC_ENV = re.compile(rb"(cargo::?rustc-env=)[^\r\n]*")
# cargo -v prints each rustc call with its environment.
RUNNING = re.compile(rb"(Running `)[^`\r\n]*")


def redact(data):
    data = RUSTC_ENV.sub(rb"\1" + MARK, data)
    data = RUNNING.sub(rb"\1" + MARK, data)
    for value in VALUES:
        data = data.replace(value, MARK)
    return data


def emit(data):
    sys.stdout.buffer.write(redact(data))
    sys.stdout.buffer.flush()


def run_redact():
    for line in sys.stdin.buffer:
        emit(line)
    return 0


def run_test_exes(list_path):
    with open(list_path, "w", encoding="utf-8") as listing:
        for line in sys.stdin.buffer:
            try:
                msg = json.loads(line)
            except ValueError:
                msg = None
            if not isinstance(msg, dict):
                # A line that looks like JSON but is not a message is dropped.
                if not line.lstrip().startswith(b"{"):
                    emit(line)
                continue
            reason = msg.get("reason")
            if reason == "compiler-message":
                rendered = (msg.get("message") or {}).get("rendered") or ""
                emit(rendered.encode("utf-8", "replace"))
            elif (
                reason == "compiler-artifact"
                and (msg.get("profile") or {}).get("test") is True
                and msg.get("executable")
                and msg.get("manifest_path")
            ):
                exe = msg["executable"]
                crate_dir = os.path.dirname(msg["manifest_path"])
                if any(c in exe + crate_dir for c in "\t\r\n"):
                    print("error: unexpected characters in " + repr(exe), file=sys.stderr)
                    return 1
                listing.write(exe + "\t" + crate_dir + "\n")
            # Everything else is dropped: build-script-executed carries the
            # build variables in its env.
    return 0


def field(d, path):
    for key in path.split("."):
        if not isinstance(d, dict) or key not in d:
            return None
        d = d[key]
    return d


def run_vm_status(kind):
    try:
        d = json.load(sys.stdin)
    except ValueError:
        print("vmpal status gave no JSON")
        return 1
    why = []
    if kind == "vm":
        if field(d, "state") != "running":
            why.append("state=%s" % field(d, "state"))
        if field(d, "available") is not True:
            why.append("available=%s" % field(d, "available"))
        if field(d, "vm.tools.connected") is not True:
            why.append("VMPal Tools connected=%s" % field(d, "vm.tools.connected"))
        if field(d, "enabled") is not True or field(d, "authorized") is not True:
            why.append("agent control is off (enabled=%s, authorized=%s)" % (field(d, "enabled"), field(d, "authorized")))
    if field(d, "executionAvailable") is not True:
        why.append("executionAvailable=%s" % field(d, "executionAvailable"))
    controller = field(d, "controller")
    if controller != "free" and (kind == "vm" or controller is not None):
        why.append("busy: controller=%s" % controller)
    mask = field(d, "mask.state")
    if mask != "off" and (kind == "vm" or mask is not None):
        why.append("busy: mask=%s" % mask)
    # Running exec jobs: the key is not documented in `vmpal --help`, so any
    # of these, when present and non-empty, means busy.
    for key in ("jobs", "executions", "execJobs", "runningJobs"):
        value = d.get(key)
        if value and not isinstance(value, bool):
            why.append("busy: %s=%s" % (key, json.dumps(value)[:80]))
    if why:
        print(", ".join(why))
        return 1
    return 0


def run_target_dir():
    print(json.load(sys.stdin)["target_directory"])
    return 0


def run_appx_manifest(template, *values):
    names = ("IDENTITY_NAME", "PUBLISHER", "PUBLISHER_DISPLAY_NAME", "VERSION", "ARCH")
    placeholder = re.compile("@([A-Z_]+)@")
    fill = {}
    for name, value in zip(names, values):
        # "--" would end the comment that names every placeholder.
        if not value.strip() or not value.isprintable() or "--" in value or placeholder.search(value):
            sys.exit("error: bad manifest value for %s: %r" % (name, value))
        fill[name] = escape(value, {"\"": "&quot;"})
    with open(template, encoding="utf-8") as f:
        text = f.read()
    text = placeholder.sub(lambda m: fill.get(m.group(1), m.group(0)), text)
    left = placeholder.search(text)
    if left:
        sys.exit("error: %s has an unknown placeholder %s" % (template, left.group(0)))
    ET.fromstring(text)
    sys.stdout.buffer.write(text.encode("utf-8"))
    return 0


mode = sys.argv[1]
if mode == "redact":
    sys.exit(run_redact())
if mode == "test-exes":
    sys.exit(run_test_exes(sys.argv[2]))
if mode == "vm-status":
    sys.exit(run_vm_status(sys.argv[2]))
if mode == "target-dir":
    sys.exit(run_target_dir())
if mode == "appx-manifest":
    sys.exit(run_appx_manifest(*sys.argv[2:]))
sys.exit("unknown filter mode " + mode)
'

py() { python3 -I -c "$PY" "$@"; }
redact() { py redact; }
# Runs "$@" with its stdout and stderr through the redaction filter. pipefail
# makes the status the command's own.
run_redacted() { "$@" 2>&1 | redact; }
# Runs "$@", whose stdout is cargo's JSON stream, into the test-executable
# filter, which writes the executables and their crate dirs to $1. The
# command's stderr and the filter's compiler messages go through redaction.
run_exe_filter() {
  local list="$1"
  shift
  { "$@" 2>&3 | py test-exes "$list"; } 3>&1 | redact
}

# --- selftest ----------------------------------------------------------------
do_selftest() {
  local fake_id="selftest-id-4f1c9a" fake_secret="selftest-secret-8b2e7d"
  local fake_fonts="selftest-fonts-31aa6e" fake_mapkit="selftest-mapkit-77c0d2"
  local out rc=0 list expected failed=0 s
  export GDRIVE_CLIENT_ID="$fake_id" GDRIVE_CLIENT_SECRET="$fake_secret"
  export GOOGLE_FONTS_API_KEY="$fake_fonts" MEMLORE_MAPKIT_TOKEN="$fake_mapkit"

  # A failed build script's dump on stdout, a -v Running line and stray values
  # on stderr, as cargo prints them.
  # shellcheck disable=SC2329 # called through run_redacted
  fake_cargo() {
    echo "   Compiling memlore v0.0.0 (/src/src-tauri)"
    echo "cargo:rustc-env=GDRIVE_CLIENT_SECRET=x"
    echo "  --- stdout"
    echo "  cargo::rustc-env=GOOGLE_FONTS_API_KEY=$fake_fonts"
    echo "     Running \`CARGO=/x GDRIVE_CLIENT_ID=$fake_id MEMLORE_MAPKIT_TOKEN=$fake_mapkit rustc --crate-name memlore\`" >&2
    echo "warning: the token $fake_secret sits mid-line" >&2
    echo "selftest benign line" >&2
    return 3
  }
  out="$(run_redacted fake_cargo)" || rc=$?
  [ "$rc" -eq 3 ] || {
    echo "selftest FAIL: the command's exit status 3 came through as $rc" >&2
    failed=1
  }
  for s in "$fake_id" "$fake_secret" "$fake_fonts" "$fake_mapkit" "GDRIVE_CLIENT_SECRET=x"; do
    if [[ "$out" == *"$s"* ]]; then
      echo "selftest FAIL: the redaction filter let a fake value through" >&2
      failed=1
    fi
  done
  [[ "$out" == *"<redacted>"* ]] || {
    echo "selftest FAIL: no <redacted> mark in the filtered output" >&2
    failed=1
  }
  [[ "$out" == *"selftest benign line"* ]] || {
    echo "selftest FAIL: the filter dropped a benign line" >&2
    failed=1
  }

  # The test-executable filter on a fake cargo JSON stream.
  # shellcheck disable=SC2329 # called through run_exe_filter
  fake_json() {
    printf '%s\n' '{"reason":"build-script-executed","package_id":"memlore","env":[["GDRIVE_CLIENT_SECRET","'"$fake_secret"'"]]}'
    printf '%s\n' '{"reason":"compiler-message","message":{"rendered":"error: bad '"$fake_id"'\n"}}'
    printf '%s\n' '{"reason":"compiler-artifact","profile":{"test":true},"executable":"/t/deps/app_lib-1.exe","manifest_path":"/src/src-tauri/Cargo.toml"}'
    printf '%s\n' '{"reason":"compiler-artifact","profile":{"test":false},"executable":"/t/memlore.exe","manifest_path":"/src/src-tauri/Cargo.toml"}'
    printf '%s\n' '{"reason":"broken json '"$fake_mapkit"
    echo "  cargo:rustc-env=MEMLORE_MAPKIT_TOKEN=$fake_mapkit" >&2
    return 0
  }
  list="$(mktemp)"
  rc=0
  out="$(run_exe_filter "$list" fake_json)" || rc=$?
  expected="$(printf '/t/deps/app_lib-1.exe\t/src/src-tauri')"
  if [ "$rc" -ne 0 ] || [ "$(cat "$list")" != "$expected" ]; then
    echo "selftest FAIL: the test-executable filter (exit $rc) did not list exactly the one test executable" >&2
    failed=1
  fi
  rm -f "$list"
  for s in "$fake_id" "$fake_secret" "$fake_fonts" "$fake_mapkit"; do
    if [[ "$out" == *"$s"* ]]; then
      echo "selftest FAIL: the test-executable filter let a fake value through" >&2
      failed=1
    fi
  done
  [[ "$out" == *"error: bad <redacted>"* ]] || {
    echo "selftest FAIL: the compiler message did not come through redacted" >&2
    failed=1
  }

  # The import check on synthetic PE files.
  python3 -I -B "$root/scripts/windows/check-imports.py" --selftest || {
    echo "selftest FAIL: the import check" >&2
    failed=1
  }

  [ "$failed" -eq 0 ] || die "selftest failed"
  echo "==> redaction filter: rustc-env lines, Running lines and all four values redacted; exit status kept"
  echo "==> test-executable filter: one test executable listed, build-script env dropped, compiler message redacted"
  echo "WIN OK selftest $arch"
}

if [ "$mode" = selftest ]; then
  do_selftest
  exit 0
fi

# --- VM selection (before any toolchain check) --------------------------------
vm=""
vm_label=""
case "$mode" in
  setup | test | example | install | disk | msix)
    # setup and msix --mac-only need no VM.
    if [ "$mac_only" -eq 1 ]; then
      :
    elif [ "$mode" = install ] && [ "$pc" -eq 1 ]; then
      [ -n "${MEMLORE_WIN_X64_PC:-}" ] ||
        die 'MEMLORE_WIN_X64_PC is not set (see "The VMs" in the global CLAUDE.md)'
      vm="$MEMLORE_WIN_X64_PC"
      vm_label="the x64 test PC"
    else
      [ -n "${MEMLORE_WIN_VM:-}" ] ||
        die 'MEMLORE_WIN_VM is not set (see "The VMs" in the global CLAUDE.md)'
      vm="$MEMLORE_WIN_VM"
      vm_label="the Windows VM"
    fi
    if command -v vmpal >/dev/null 2>&1; then
      VMPAL=(vmpal)
    else
      [ -x "$VMPAL_APP_CLI" ] || die "VMPal CLI not found (neither vmpal on PATH nor $VMPAL_APP_CLI)"
      VMPAL=("$VMPAL_APP_CLI" --cli)
    fi
    ;;
esac

case "$mode" in
  check | clippy | test | example | build-debug | build-release)
    [ -z "${MEMLORE_UPDATE_ENDPOINT_TEST+x}" ] ||
      die "MEMLORE_UPDATE_ENDPOINT_TEST is set: only build-rc takes it (unset it)"
    ;;
esac
# build-debug always builds the dev identity (scripts/tauri.sh honours this).
[ "$mode" != build-debug ] || unset MEMLORE_PROD_IDENTITY

# Refuses a VM (or the PC) that is not running, has no agent control, or is
# busy (controller not free, a mask up, exec jobs running).
vm_preflight() {
  local kind=vm status rc=0 why
  [ "$pc" -eq 0 ] || kind=pc
  status="$("${VMPAL[@]}" status "$vm" --json)" || rc=$?
  [ "$rc" -eq 0 ] || die "$vm_label ($vm) is not running or unreachable: $status"
  why="$(printf '%s' "$status" | py vm-status "$kind")" ||
    die "$vm_label ($vm) cannot be used now: $why"
}

# Runs one PowerShell command line in the VM, its output through redaction.
guest_ps() {
  "${VMPAL[@]}" exec "$vm" -- powershell.exe -NoProfile -NonInteractive -Command "$1" 2>&1 | redact
}

# The OpenSSL version pinned in vm-setup.ps1 (OPENSSL_PIN; its SHA-256 line must
# be there too, checked in the VM), refused unless it equals the openssl-src
# version in the Cargo.lock at $1.
read_openssl_pin() {
  local lock="$1" ps1="$root/scripts/windows/vm-setup.ps1"
  local q="'" line pin="" sha="" lock_versions
  local re_ver="^[[:space:]]*[\$]OpenSslVersion[[:space:]]*=[[:space:]]*${q}([0-9]+[.][0-9]+[.][0-9]+)${q}"
  local re_sha="^[[:space:]]*[\$]OpenSslSha256[[:space:]]*=[[:space:]]*${q}([0-9a-fA-F]{64})${q}"
  [ -f "$ps1" ] || die "no scripts/windows/vm-setup.ps1 (the OpenSSL pin): $SETUP_HINT"
  while IFS= read -r line || [ -n "$line" ]; do
    line="${line%$'\r'}"
    if [[ "$line" =~ $re_ver ]]; then pin="${BASH_REMATCH[1]}"; fi
    if [[ "$line" =~ $re_sha ]]; then sha="${BASH_REMATCH[1]}"; fi
  done <"$ps1"
  [ -n "$pin" ] || die "no \$OpenSslVersion = '<x.y.z>' line in scripts/windows/vm-setup.ps1"
  [ -n "$sha" ] || die "no \$OpenSslSha256 = '<64 hex>' line in scripts/windows/vm-setup.ps1"

  lock_versions="$(awk '/^name = "openssl-src"$/ { getline; print }' "$lock" |
    sed -n 's/^version = "[^+"]*+\([^"]*\)"$/\1/p' | sort -u)"
  [ -n "$lock_versions" ] || die "no openssl-src in src-tauri/Cargo.lock"
  [ "$(printf '%s\n' "$lock_versions" | wc -l | tr -d ' ')" -eq 1 ] ||
    die "more than one openssl-src version in src-tauri/Cargo.lock: $(printf '%s ' "$lock_versions")"
  [ "$pin" = "$lock_versions" ] ||
    die "the OpenSSL pin in vm-setup.ps1 is $pin but Cargo.lock's openssl-src vendors $lock_versions: update the pin (version and SHA-256), then rerun vm.sh setup"
  OPENSSL_PIN="$pin"
}

# --- setup -------------------------------------------------------------------
WIN_TRIPLES=(aarch64-pc-windows-msvc x86_64-pc-windows-msvc)
GUEST_BUILD='C:\Build\Memlore'

# Mac half: installs only what is missing, so a second run installs nothing.
setup_mac() {
  local llvm installed t a
  [ -d "$SSD_VOLUME" ] || die "Thi2TB is not mounted (no $SSD_VOLUME)"
  for t in cargo rustup; do
    command -v "$t" >/dev/null 2>&1 || die "$t not found: install Rust with rustup first"
  done
  command -v brew >/dev/null 2>&1 || die "Homebrew not found: install it first (https://brew.sh)"

  if command -v cargo-xwin >/dev/null 2>&1; then
    echo "==> cargo-xwin: installed"
  else
    echo "==> cargo install --locked cargo-xwin"
    run_redacted cargo install --locked cargo-xwin || die "cargo install cargo-xwin failed"
  fi
  llvm="$(brew --prefix llvm)/bin"
  if [ -x "$llvm/clang" ]; then
    echo "==> Homebrew llvm: installed"
  else
    echo "==> brew install llvm"
    run_redacted brew install llvm || die "brew install llvm failed"
    llvm="$(brew --prefix llvm)/bin"
    [ -x "$llvm/clang" ] || die "no clang in $llvm after brew install llvm"
  fi
  if command -v makensis >/dev/null 2>&1; then
    echo "==> makensis: installed"
  else
    echo "==> brew install makensis"
    run_redacted brew install makensis || die "brew install makensis failed"
  fi
  installed="$(rustup target list --installed)" || die "rustup target list failed"
  for t in "${WIN_TRIPLES[@]}"; do
    if grep -qx "$t" <<<"$installed"; then
      echo "==> rustup target $t: installed"
    else
      echo "==> rustup target add $t"
      run_redacted rustup target add "$t" || die "rustup target add $t failed"
    fi
  done

  # cargo-xwin downloads the MSVC CRT and Windows SDK into its cache when they
  # are missing (both arches, its default) and reuses them otherwise.
  echo "==> xwin MSVC CRT/SDK cache: $XWIN_CACHE"
  mkdir -p "$XWIN_CACHE"
  for t in "${WIN_TRIPLES[@]}"; do
    # Only stderr (progress, errors) is shown: stdout is the environment it prints.
    { PATH="$llvm:$PATH" XWIN_CACHE_DIR="$XWIN_CACHE" XWIN_ACCEPT_LICENSE=1 \
      cargo xwin env --target "$t" 2>&1 >/dev/null; } | redact ||
      die "cargo xwin env --target $t failed (the xwin cache in $XWIN_CACHE)"
  done
  [ -f "$XWIN_CACHE/xwin/DONE" ] || die "the xwin cache in $XWIN_CACHE is incomplete (no xwin/DONE)"
  for a in aarch64 x86_64; do
    [ -d "$XWIN_CACHE/xwin/crt/lib/$a" ] && [ -d "$XWIN_CACHE/xwin/sdk/lib/um/$a" ] ||
      die "the xwin cache in $XWIN_CACHE has no $a CRT/SDK libs"
  done

  echo "cargo-xwin: $(cargo-xwin --version 2>&1 | head -n 1)"
  echo "makensis: $(makensis -VERSION 2>&1 | head -n 1)"
  echo "clang: $("$llvm/clang" --version 2>&1 | head -n 1) ($llvm/clang)"
}

sha256_of() { shasum -a 256 "$1" | cut -d ' ' -f 1; }

# True when $ORT_ARM64_DIR holds the unpacked libs, matching its SHA256SUMS
# and the pinned DLL hash.
ort_arm64_ok() {
  local dir="$ORT_ARM64_DIR"
  [ -f "$dir/lib/onnxruntime.dll" ] && [ -f "$dir/lib/onnxruntime.lib" ] && [ -f "$dir/SHA256SUMS" ] &&
    grep -qx "$ORT_ARM64_DLL_SHA256  lib/onnxruntime.dll" "$dir/SHA256SUMS" &&
    grep -q '^[0-9a-f]\{64\}  lib/onnxruntime\.lib$' "$dir/SHA256SUMS" &&
    (cd "$dir" && shasum -a 256 --check --quiet SHA256SUMS) >/dev/null 2>&1
}

# The official ONNX Runtime win-arm64 archive, downloaded once into
# $ORT_BASE/<version>/ (refused unless its SHA-256 is the pin), and its libs
# unpacked to $ORT_ARM64_DIR. A second run downloads and unpacks nothing.
setup_ort_arm64() {
  local dir="$ORT_BASE/$ORT_ARM64_VERSION" zip stage got
  zip="$dir/$ORT_ARM64_NAME.zip"
  mkdir -p "$dir"
  if [ -f "$zip" ] && [ "$(sha256_of "$zip")" = "$ORT_ARM64_SHA256" ]; then
    echo "==> ONNX Runtime $ORT_ARM64_VERSION win-arm64 archive: cached, SHA-256 ok ($zip)"
  else
    echo "==> downloading $ORT_ARM64_URL"
    rm -f "$zip" "$zip.part"
    curl -fsSL --proto '=https' --tlsv1.2 -o "$zip.part" "$ORT_ARM64_URL" ||
      die "could not download $ORT_ARM64_URL"
    got="$(sha256_of "$zip.part")"
    if [ "$got" != "$ORT_ARM64_SHA256" ]; then
      rm -f "$zip.part"
      die "$ORT_ARM64_NAME.zip has SHA-256 $got, the pin is $ORT_ARM64_SHA256: refusing it"
    fi
    mv "$zip.part" "$zip"
    echo "==> $ORT_ARM64_NAME.zip: SHA-256 $got (pinned)"
  fi
  if ort_arm64_ok; then
    echo "==> ONNX Runtime $ORT_ARM64_VERSION win-arm64 libs: $ORT_ARM64_DIR (SHA256SUMS ok)"
    return 0
  fi
  stage="$dir/.stage"
  rm -rf "$stage"
  mkdir -p "$stage"
  unzip -q "$zip" "${ORT_ARM64_MEMBERS[@]/#/$ORT_ARM64_NAME/}" -d "$stage" ||
    die "could not unpack $zip"
  got="$(sha256_of "$stage/$ORT_ARM64_NAME/lib/onnxruntime.dll")"
  [ "$got" = "$ORT_ARM64_DLL_SHA256" ] ||
    die "onnxruntime.dll in $ORT_ARM64_NAME.zip has SHA-256 $got, the pin is $ORT_ARM64_DLL_SHA256"
  (cd "$stage/$ORT_ARM64_NAME" && shasum -a 256 lib/onnxruntime.dll lib/onnxruntime.lib >SHA256SUMS) ||
    die "could not write SHA256SUMS for $ORT_ARM64_NAME"
  rm -rf "$ORT_ARM64_DIR"
  mv "$stage/$ORT_ARM64_NAME" "$ORT_ARM64_DIR"
  rm -rf "$stage"
  ort_arm64_ok || die "the unpacked ONNX Runtime in $ORT_ARM64_DIR does not check out"
  echo "==> ONNX Runtime $ORT_ARM64_VERSION win-arm64 libs: $ORT_ARM64_DIR"
  sed 's/^/    /' "$ORT_ARM64_DIR/SHA256SUMS"
}

# Sets VCRT_URL, VCRT_SHA256, VCRT_SUMS and VCRT_DIR to the pins of arch $1.
vcrt_pin() {
  case "$1" in
    arm64) VCRT_URL="$VCRT_ARM64_URL" VCRT_SHA256="$VCRT_ARM64_SHA256" VCRT_SUMS="$VCRT_ARM64_SUMS" ;;
    x64) VCRT_URL="$VCRT_X64_URL" VCRT_SHA256="$VCRT_X64_SHA256" VCRT_SUMS="$VCRT_X64_SUMS" ;;
  esac
  VCRT_DIR="$VCRT_BASE/$VCRT_VERSION/$1"
}

# True when the runtime DLLs of arch $1 are unpacked and match the pins.
vcrt_ok() {
  vcrt_pin "$1"
  [ -f "$VCRT_DIR/SHA256SUMS" ] && [ "$(cat "$VCRT_DIR/SHA256SUMS")" = "$VCRT_SUMS" ] &&
    (cd "$VCRT_DIR" && shasum -a 256 --check --quiet SHA256SUMS) >/dev/null 2>&1
}

# Microsoft's Visual C++ runtime packages, downloaded once into
# $VCRT_BASE/<version>/ (refused unless the SHA-256 is the pin), and the pinned
# DLLs unpacked to <arch>/ there. A second run downloads and unpacks nothing.
setup_vcrt() {
  local a dir="$VCRT_BASE/$VCRT_VERSION" vsix name got stage members
  mkdir -p "$dir"
  for a in arm64 x64; do
    vcrt_pin "$a"
    name="$(basename "$VCRT_URL")"
    vsix="$dir/$name"
    if [ -f "$vsix" ] && [ "$(sha256_of "$vsix")" = "$VCRT_SHA256" ]; then
      echo "==> Visual C++ runtime $VCRT_VERSION $a package: cached, SHA-256 ok ($vsix)"
    else
      echo "==> downloading $VCRT_URL"
      rm -f "$vsix" "$vsix.part"
      curl -fsSL --proto '=https' --tlsv1.2 -o "$vsix.part" "$VCRT_URL" ||
        die "could not download $VCRT_URL"
      got="$(sha256_of "$vsix.part")"
      if [ "$got" != "$VCRT_SHA256" ]; then
        rm -f "$vsix.part"
        die "$name has SHA-256 $got, the pin is $VCRT_SHA256: refusing it"
      fi
      mv "$vsix.part" "$vsix"
      echo "==> $name: SHA-256 $got (pinned)"
    fi
    if vcrt_ok "$a"; then
      echo "==> Visual C++ runtime $VCRT_VERSION $a DLLs: $VCRT_DIR (SHA256SUMS ok)"
      continue
    fi
    stage="$dir/.stage"
    rm -rf "$stage"
    mkdir -p "$stage"
    members=()
    while read -r _ got; do
      members+=("$VCRT_MEMBERS/$a/Microsoft.VC143.CRT/$got")
    done <<<"$VCRT_SUMS"
    # A .vsix is a zip.
    unzip -q -j "$vsix" "${members[@]}" -d "$stage" || die "could not unpack $vsix"
    printf '%s\n' "$VCRT_SUMS" >"$stage/SHA256SUMS"
    (cd "$stage" && shasum -a 256 --check --quiet SHA256SUMS) >&2 ||
      die "a DLL in $name differs from its pinned SHA-256: refusing it"
    rm -rf "$VCRT_DIR"
    mv "$stage" "$VCRT_DIR"
    vcrt_ok "$a" || die "the unpacked Visual C++ runtime in $VCRT_DIR does not check out"
    echo "==> Visual C++ runtime $VCRT_VERSION $a DLLs: $VCRT_DIR"
    sed 's/^/    /' "$VCRT_DIR/SHA256SUMS"
  done
}

# Every DLL that ships next to memlore.exe on arch $1, one path per line: the one
# list for the installer, the Store package, the test bundle and the import check.
shipped_dlls() {
  local name
  [ "$1" != arm64 ] || echo "$ORT_ARM64_DIR/lib/onnxruntime.dll"
  vcrt_pin "$1"
  while read -r _ name; do
    echo "$VCRT_DIR/$name"
  done <<<"$VCRT_SUMS"
}

# Refuses the app exe $1 when it, or a DLL shipped with it ($2 and on), imports a
# DLL that is neither shipped nor part of Windows: the app would not start.
check_imports() {
  python3 -I -B "$root/scripts/windows/check-imports.py" "$@" ||
    die "refusing $1: a DLL that is missing next to it keeps the app from starting (shipped_dlls in vm.sh)"
}

# Runs vm-setup.ps1 (copied to $GUEST_BUILD) in the VM, output through redaction.
guest_setup() {
  "${VMPAL[@]}" exec "$vm" --timeout 6h -- powershell.exe -NoProfile -NonInteractive \
    -ExecutionPolicy Bypass -File "$GUEST_BUILD\\vm-setup.ps1" "$@" 2>&1 | redact
}

# VM half: vm-setup.ps1 -OpenSsl in the VM, then each triple's libs to
# $OPENSSL_BASE/<triple>/ with VERSION and SHA256SUMS (the preflight contract).
setup_vm() {
  local t f zip stage got
  read_openssl_pin "$root/src-tauri/Cargo.lock"
  vm_preflight
  echo "==> copying vm-setup.ps1 to $vm_label ($GUEST_BUILD)"
  "${VMPAL[@]}" cp "$root/scripts/windows/vm-setup.ps1" "$vm:Downloads" 2>&1 | redact ||
    die "copy to $vm_label failed"
  guest_ps "New-Item -ItemType Directory -Force -Path '$GUEST_BUILD' | Out-Null; Move-Item -LiteralPath (Join-Path \$env:USERPROFILE 'Downloads\\vm-setup.ps1') -Destination '$GUEST_BUILD\\vm-setup.ps1' -Force" ||
    die "could not move vm-setup.ps1 to $GUEST_BUILD in $vm_label"
  echo "==> vm-setup.ps1 -OpenSsl in $vm_label (OpenSSL $OPENSSL_PIN)"
  guest_setup -OpenSsl || die "vm-setup.ps1 failed in $vm_label"

  mkdir -p "$OPENSSL_BASE"
  for t in "${WIN_TRIPLES[@]}"; do
    zip="memlore-openssl-$t.zip"
    stage="$OPENSSL_BASE/.stage-$t"
    echo "==> copying OpenSSL $OPENSSL_PIN for $t from $vm_label"
    guest_ps "\$z = Join-Path \$env:USERPROFILE 'Downloads\\$zip'; Remove-Item -LiteralPath \$z -Force -ErrorAction SilentlyContinue; tar.exe -a -cf \$z -C '$GUEST_BUILD\\openssl' '$t'; exit \$LASTEXITCODE" ||
      die "could not zip $GUEST_BUILD\\openssl\\$t in $vm_label"
    rm -rf "$stage"
    mkdir -p "$stage"
    "${VMPAL[@]}" cp "$vm:Downloads\\$zip" "$stage/$zip" 2>&1 | redact || die "copy from $vm_label failed"
    guest_ps "Remove-Item -LiteralPath (Join-Path \$env:USERPROFILE 'Downloads\\$zip') -Force -ErrorAction SilentlyContinue" || true
    ditto -x -k "$stage/$zip" "$stage" || die "could not unpack $zip"
    rm -f "$stage/$zip"
    for f in include/openssl/opensslv.h lib/libcrypto.lib lib/libssl.lib VERSION; do
      [ -f "$stage/$t/$f" ] || die "no $f in the OpenSSL folder for $t from $vm_label"
    done
    got="$(tr -d ' \r\n' <"$stage/$t/VERSION")"
    [ "$got" = "$OPENSSL_PIN" ] || die "the OpenSSL for $t from $vm_label is $got, the pin is $OPENSSL_PIN"
    printf '%s\n' "$OPENSSL_PIN" >"$stage/$t/VERSION"
    (cd "$stage/$t" && shasum -a 256 lib/libcrypto.lib lib/libssl.lib >SHA256SUMS) ||
      die "could not write SHA256SUMS for $t"
    rm -rf "${OPENSSL_BASE:?}/$t"
    mv "$stage/$t" "$OPENSSL_BASE/$t"
    rm -rf "$stage"
    echo "==> OpenSSL $OPENSSL_PIN for $t: $OPENSSL_BASE/$t"
    sed 's/^/    /' "$OPENSSL_BASE/$t/SHA256SUMS"
  done
}

do_setup() {
  setup_mac
  setup_ort_arm64
  setup_vcrt
  [ "$mac_only" -eq 1 ] || setup_vm
  echo "WIN OK setup $arch"
}

# --- disk --------------------------------------------------------------------
do_disk() {
  vm_preflight
  guest_ps "\$c = Get-PSDrive C; 'C: free {0:N1} GB of {1:N1} GB' -f (\$c.Free / 1GB), ((\$c.Used + \$c.Free) / 1GB); \$b = 'C:\\Build\\Memlore'; if (Test-Path -LiteralPath \$b) { \$s = (Get-ChildItem -LiteralPath \$b -Recurse -Force -File -ErrorAction SilentlyContinue | Measure-Object -Property Length -Sum).Sum; '{0}: {1:N2} GB' -f \$b, (\$s / 1GB) } else { \$b + ': absent' }" ||
    die "could not read the disk use of $vm_label"
  echo "WIN OK disk $arch"
}

# --- install -----------------------------------------------------------------
do_install() {
  local setup="${positional[0]:-}" f
  if [ -z "$setup" ]; then
    # The newest installer of this arch that a build mode left in $OUT_BASE.
    for f in "$OUT_BASE"/*/*_"$arch"-setup.exe; do
      [ -f "$f" ] || continue
      if [ -z "$setup" ] || [ "$f" -nt "$setup" ]; then setup="$f"; fi
    done
    [ -n "$setup" ] || die "no *_${arch}-setup.exe in $OUT_BASE/*/; build one first or pass its path"
  fi
  [ -f "$setup" ] || die "no installer at $setup"
  case "$(basename "$setup")" in
    Memlore*-setup.exe) ;;
    *) die "$setup is not a Memlore *-setup.exe" ;;
  esac
  vm_preflight
  echo "==> deleting older Memlore installers in $vm_label's Downloads"
  guest_ps "Remove-Item -Path (Join-Path \$env:USERPROFILE 'Downloads\\Memlore*-setup.exe') -Force -ErrorAction SilentlyContinue" ||
    die "could not clean $vm_label's Downloads"
  echo "==> copying $(basename "$setup") to $vm_label's Downloads"
  "${VMPAL[@]}" cp "$setup" "$vm:Downloads" 2>&1 | redact || die "copy to $vm_label failed"
  echo "WIN OK install $arch"
}

# --- msix --------------------------------------------------------------------
# The pinned NuGet package that holds makeappx.exe, downloaded once into
# $SDK_TOOLS_NUPKG and refused unless its SHA-256 is the pin.
fetch_sdk_tools() {
  local got
  if [ -f "$SDK_TOOLS_NUPKG" ] && [ "$(sha256_of "$SDK_TOOLS_NUPKG")" = "$SDK_TOOLS_SHA256" ]; then
    echo "==> $SDK_TOOLS_NAME: cached, SHA-256 ok"
    return 0
  fi
  echo "==> downloading $SDK_TOOLS_URL"
  mkdir -p "$(dirname "$SDK_TOOLS_NUPKG")"
  rm -f "$SDK_TOOLS_NUPKG" "$SDK_TOOLS_NUPKG.part"
  curl -fsSL --proto '=https' --tlsv1.2 -o "$SDK_TOOLS_NUPKG.part" "$SDK_TOOLS_URL" ||
    die "could not download $SDK_TOOLS_URL"
  got="$(sha256_of "$SDK_TOOLS_NUPKG.part")"
  if [ "$got" != "$SDK_TOOLS_SHA256" ]; then
    rm -f "$SDK_TOOLS_NUPKG.part"
    die "$SDK_TOOLS_NAME has SHA-256 $got, the pin is $SDK_TOOLS_SHA256: refusing it"
  fi
  mv "$SDK_TOOLS_NUPKG.part" "$SDK_TOOLS_NUPKG"
  echo "==> $SDK_TOOLS_NAME: SHA-256 $got (pinned)"
}

# $1/tools (makeappx.exe and what it loads) and one package folder per arch,
# $1/arm64 and $1/x64, with what the NSIS installer puts in the install folder:
# memlore.exe and shipped_dlls. Must stay equal to ROOT_FILES in
# msix/validate-bundle.py.
stage_msix() {
  local a f src="$root/scripts/windows/msix"
  mkdir -p "$1/tools"
  unzip -q "$SDK_TOOLS_NUPKG" "${MAKEAPPX_MEMBERS[@]/#/$MAKEAPPX_DIR/}" -d "$1/nupkg" ||
    die "could not unpack $SDK_TOOLS_NUPKG"
  mv "$1/nupkg/$MAKEAPPX_DIR"/* "$1/tools/"
  rm -rf "$1/nupkg"
  for a in arm64 x64; do
    mkdir -p "$1/$a/Assets"
    py appx-manifest "$src/AppxManifest.xml.in" "$msix_name" "$msix_publisher" "$msix_display" \
      "$msix_version" "$a" >"$1/$a/AppxManifest.xml" || die "could not fill the $a manifest"
    cp "$src/Assets/"*.png "$1/$a/Assets/"
  done
  cp "$msix_arm64" "$1/arm64/memlore.exe"
  cp "$msix_x64" "$1/x64/memlore.exe"
  for a in arm64 x64; do
    while IFS= read -r f; do
      cp "$f" "$1/$a/"
    done < <(shipped_dlls "$a")
    echo "==> import check of the $a package"
    check_imports "$1/$a/memlore.exe" "$1/$a/"*.dll
  done
}

do_msix() {
  # run, work and guest_dirty stay global: the EXIT trap reads them.
  local out="$OUT_BASE/msix" name="Memlore_$msix_version.msixbundle" guest a f
  [ -d "$SSD_VOLUME" ] || die "Thi2TB is not mounted (no $SSD_VOLUME)"
  for f in "$msix_arm64" "$msix_x64"; do
    [ -f "$f" ] || die "no app exe at $f"
  done
  ort_arm64_ok || die "no verified ONNX Runtime $ORT_ARM64_VERSION win-arm64 in $ORT_ARM64_DIR: $SETUP_HINT"
  for a in arm64 x64; do
    vcrt_ok "$a" || die "no verified Visual C++ runtime $VCRT_VERSION in $VCRT_DIR: $SETUP_HINT"
  done
  fetch_sdk_tools
  run="memlore-msix-$(date +%m%d%H%M%S)"
  work="$out/work"
  guest="$GUEST_MSIX\\$run"
  guest_dirty=0
  rm -rf "$out"
  mkdir -p "$work/$run"
  stage_msix "$work/$run"
  if [ "$mac_only" -eq 1 ]; then
    mv "$work/$run" "$out/stage"
    rmdir "$work"
    echo "==> stage: $out/stage"
    echo "WIN OK msix --mac-only"
    return 0
  fi

  cleanup_msix() {
    if [ "$guest_dirty" -eq 1 ]; then
      echo "==> deleting the package folders in $vm_label"
      guest_ps "Remove-Item -Path (Join-Path \$env:USERPROFILE 'Downloads\\$run.*') -Force -ErrorAction SilentlyContinue; Remove-Item -LiteralPath '$GUEST_MSIX\\$run' -Recurse -Force -ErrorAction SilentlyContinue" || true
    fi
    rm -rf "$work"
  }
  trap cleanup_msix EXIT
  ditto -c -k --norsrc --noextattr --keepParent "$work/$run" "$work/$run.zip"

  vm_preflight
  echo "==> copying $run.zip to $vm_label's Downloads"
  guest_dirty=1
  guest_ps "New-Item -ItemType Directory -Force -Path '$GUEST_MSIX' | Out-Null; Remove-Item -Path (Join-Path \$env:USERPROFILE 'Downloads\\memlore-msix-*') -Force -ErrorAction SilentlyContinue; Remove-Item -Path '$GUEST_MSIX\\memlore-msix-*' -Recurse -Force -ErrorAction SilentlyContinue" ||
    die "could not prepare $GUEST_MSIX in $vm_label"
  "${VMPAL[@]}" cp "$work/$run.zip" "$vm:Downloads" 2>&1 | redact || die "copy to $vm_label failed"
  guest_ps "tar.exe -xf (Join-Path \$env:USERPROFILE 'Downloads\\$run.zip') -C '$GUEST_MSIX'; if (\$LASTEXITCODE -ne 0) { exit \$LASTEXITCODE }; Get-ChildItem -LiteralPath '$guest' -Recurse -File | Unblock-File; New-Item -ItemType Directory -Path '$guest\\bundle' | Out-Null" ||
    die "could not unpack $run.zip in $vm_label"

  for a in arm64 x64; do
    echo "==> makeappx pack ($a) in $vm_label"
    guest_ps "& '$guest\\tools\\makeappx.exe' pack /v /o /h SHA256 /d '$guest\\$a' /p '$guest\\bundle\\Memlore_${msix_version}_$a.msix'; exit \$LASTEXITCODE" ||
      die "makeappx pack failed for $a"
  done
  # /bv: without it the bundle's version is the current date and time.
  echo "==> makeappx bundle in $vm_label"
  guest_ps "& '$guest\\tools\\makeappx.exe' bundle /v /o /bv $msix_version /d '$guest\\bundle' /p (Join-Path \$env:USERPROFILE 'Downloads\\$run.msixbundle'); exit \$LASTEXITCODE" ||
    die "makeappx bundle failed"
  "${VMPAL[@]}" cp "$vm:Downloads\\$run.msixbundle" "$work/$run.msixbundle" 2>&1 | redact || die "copy from $vm_label failed"
  [ -s "$work/$run.msixbundle" ] || die "no bundle came back from $vm_label"
  mv "$work/$run.msixbundle" "$out/$name"
  mv "$work/$run" "$out/stage"
  trap - EXIT
  cleanup_msix
  echo "==> stage: $out/stage"
  echo "==> bundle: $out/$name"
  echo "WIN OK msix"
}

case "$mode" in
  setup)
    do_setup
    exit 0
    ;;
  disk)
    do_disk
    exit 0
    ;;
  install)
    do_install
    exit 0
    ;;
  msix)
    do_msix
    exit 0
    ;;
esac

# --- cargo modes: the tree to build -------------------------------------------
[ -d "$SSD_VOLUME" ] || die "Thi2TB is not mounted (no $SSD_VOLUME)"
src_root="$root"
if [ -n "$ref" ]; then
  # A clean tree of <ref>, replaced on each run, with its own target dir so
  # the release cache survives between runs. No secret is written into it.
  commit="$(git -C "$root" rev-parse --verify --quiet "$ref^{commit}")" || die "unknown git ref '$ref'"
  echo "==> git archive $ref ($commit) into $REF_BASE/src"
  rm -rf "$REF_BASE/src"
  mkdir -p "$REF_BASE/src" "$REF_BASE/target"
  # -m: files get the time of now, not the commit's. The target dir is shared by
  # every --ref build, and cargo keeps a workspace crate of another commit when
  # the sources are older than its last build.
  git -C "$root" archive --format=tar "$commit" | tar -x -m -C "$REF_BASE/src"
  mkdir -p "$REF_BASE/src/.cargo"
  printf '[build]\ntarget-dir = "%s"\n' "$REF_BASE/target" >"$REF_BASE/src/.cargo/config.toml"
  src_root="$REF_BASE/src"
fi
cd "$src_root"

# --- preflight: prebuilt OpenSSL, then toolchains -----------------------------
preflight_openssl() {
  local dir="$OPENSSL_BASE/$triple" pin lib
  read_openssl_pin src-tauri/Cargo.lock
  pin="$OPENSSL_PIN"

  for lib in include/openssl/opensslv.h lib/libcrypto.lib lib/libssl.lib VERSION SHA256SUMS; do
    [ -f "$dir/$lib" ] || die "no prebuilt OpenSSL $dir/$lib: $SETUP_HINT"
  done
  [ "$(tr -d ' \r\n' <"$dir/VERSION")" = "$pin" ] ||
    die "the prebuilt OpenSSL in $dir is $(tr -d ' \r\n' <"$dir/VERSION"), the pin is $pin: rerun vm.sh setup"
  for lib in lib/libcrypto.lib lib/libssl.lib; do
    grep -q "^[0-9a-f]\{64\}  $lib\$" "$dir/SHA256SUMS" || die "$dir/SHA256SUMS does not list $lib: rerun vm.sh setup"
  done
  (cd "$dir" && shasum -a 256 --check --quiet SHA256SUMS) >&2 ||
    die "a prebuilt OpenSSL lib in $dir differs from its SHA256SUMS: rerun vm.sh setup"
  echo "==> OpenSSL $pin for $triple: $dir (SHA256SUMS ok)"
}

preflight_toolchain() {
  local llvm targets tool
  command -v cargo-xwin >/dev/null 2>&1 || die "cargo-xwin not found: $SETUP_HINT"
  command -v brew >/dev/null 2>&1 || die "Homebrew not found: $SETUP_HINT"
  llvm="$(brew --prefix llvm 2>/dev/null)/bin" || true
  [ -x "$llvm/clang" ] || die "no Homebrew llvm clang: $SETUP_HINT"
  targets="$(rustup target list --installed)" || die "rustup failed: $SETUP_HINT"
  grep -qx "$triple" <<<"$targets" || die "rustup target $triple is not installed: $SETUP_HINT"
  case "$mode" in build-*)
    for tool in makensis pnpm; do
      command -v "$tool" >/dev/null 2>&1 || die "$tool not found: $SETUP_HINT"
    done
    ;;
  esac
  MEMLORE_LLVM_BIN="$llvm"
}

# Windows ARM64 only: the official ONNX Runtime from `setup`, for the ort-sys
# version it was pinned against.
preflight_ort_arm64() {
  local lock_versions
  lock_versions="$(awk '/^name = "ort-sys"$/ { getline; print }' src-tauri/Cargo.lock |
    sed -n 's/^version = "\([^"]*\)"$/\1/p' | sort -u)"
  [ "$lock_versions" = "$ORT_SYS_PIN" ] ||
    die "Cargo.lock's ort-sys is '$lock_versions', but the ONNX Runtime $ORT_ARM64_VERSION win-arm64 pin in vm.sh is for ort-sys $ORT_SYS_PIN: update the pin (version, both SHA-256s)"
  ort_arm64_ok || die "no verified ONNX Runtime $ORT_ARM64_VERSION win-arm64 in $ORT_ARM64_DIR: $SETUP_HINT"
  echo "==> ONNX Runtime $ORT_ARM64_VERSION win-arm64 (dynamic): $ORT_ARM64_DIR (SHA256SUMS ok)"
}

preflight_openssl
preflight_toolchain
# An inherited value must never change how ort-sys links (x64 stays static).
unset ORT_LIB_LOCATION ORT_LIB_PROFILE ORT_PREFER_DYNAMIC_LINK
[ "$arch" != arm64 ] || preflight_ort_arm64
case "$mode" in test | build-*)
  vcrt_ok "$arch" || die "no verified Visual C++ runtime $VCRT_VERSION in $VCRT_DIR: $SETUP_HINT"
  echo "==> Visual C++ runtime $VCRT_VERSION $arch: $VCRT_DIR (SHA256SUMS ok)"
  ;;
esac

# Cross-build environment, for the Windows target only. The clang shim
# rewrites cargo-xwin's /imsvc flags for ring on aarch64; LNK4099 (no PDBs
# for the CRT) is the only linker warning suppressed.
triple_env="$(printf '%s' "$triple" | tr '[:lower:]-' '[:upper:]_')"
export MEMLORE_LLVM_BIN
export PATH="$root/scripts/windows/xwin-shims:$MEMLORE_LLVM_BIN:$PATH"
export XWIN_CACHE_DIR="$XWIN_CACHE" XWIN_ACCEPT_LICENSE=1
export "CARGO_TARGET_${triple_env}_RUSTFLAGS=-C link-arg=/IGNORE:4099"
export "${triple_env}_OPENSSL_NO_VENDOR=1"
export "${triple_env}_OPENSSL_DIR=$OPENSSL_BASE/$triple"
export "${triple_env}_OPENSSL_STATIC=1"
# ort-sys reads these unscoped: set in arm64 runs only, in every cargo mode, so
# its build script never flips between static and dynamic.
if [ "$arch" = arm64 ]; then
  export ORT_LIB_LOCATION="$ORT_ARM64_DIR" ORT_PREFER_DYNAMIC_LINK=1
fi

if [ -n "$ref" ]; then
  echo "==> pnpm install --frozen-lockfile --prefer-offline in $src_root"
  pnpm install --frozen-lockfile --prefer-offline || die "pnpm install failed in $src_root"
fi
[ -z "$vm" ] || vm_preflight

# Cargo's target dir for this tree (its .cargo/config.toml, found from the cwd).
target_dir="$(cargo metadata --format-version 1 --no-deps --manifest-path src-tauri/Cargo.toml 2>/dev/null | py target-dir)" ||
  die "cargo metadata failed in $src_root (run it there by hand to see why)"
case "$target_dir" in /?*) ;; *) die "cargo metadata gave no usable target directory: '$target_dir'" ;; esac

# --- build variables -----------------------------------------------------------
# The dev dotenv file, parsed as build.rs parses it (a real environment
# variable wins, the last line of a key wins, quotes trimmed, control
# characters rejected). Values are never printed; an empty one is not exported,
# so option_env! keeps falling back to its placeholder.
load_dev_vars() {
  local file="$main_checkout/.env" line key value name caller_set=" "
  for name in "${SECRET_NAMES[@]}"; do
    if [ -n "${!name:-}" ]; then caller_set="$caller_set$name "; else unset "$name"; fi
  done
  if [ -f "$file" ]; then
    while IFS= read -r line || [ -n "$line" ]; do
      line="${line#"${line%%[![:space:]]*}"}"
      line="${line%"${line##*[![:space:]]}"}"
      [[ -n "$line" && "$line" != \#* && "$line" == *=* ]] || continue
      key="${line%%=*}"
      key="${key%"${key##*[![:space:]]}"}"
      case " ${SECRET_NAMES[*]} " in *" $key "*) ;; *) continue ;; esac
      [[ "$caller_set" == *" $key "* ]] && continue
      value="${line#*=}"
      value="${value#"${value%%[![:space:]]*}"}"
      while [[ "$value" == \"* ]]; do value="${value#\"}"; done
      while [[ "$value" == *\" ]]; do value="${value%\"}"; done
      while [[ "$value" == \'* ]]; do value="${value#\'}"; done
      while [[ "$value" == *\' ]]; do value="${value%\'}"; done
      if [[ "$value" == *[[:cntrl:]]* ]]; then
        echo "warning: ignoring $key from the dev dotenv file: value contains control characters" >&2
        continue
      fi
      printf -v "$key" '%s' "$value"
    done <"$file"
  else
    echo "==> no dev dotenv file in the main checkout ($main_checkout)"
  fi
  for name in "${SECRET_NAMES[@]}"; do
    if [ -n "${!name:-}" ]; then
      export "${name?}"
      echo "==> build variable $name: set"
    else
      unset "$name"
      echo "==> build variable $name: unset"
    fi
  done
}

# The release values, as the macOS and Linux releases load them. The release
# file always wins over the caller's environment; never the dev dotenv file.
load_release_vars() {
  local name
  for name in "${SECRET_NAMES[@]}"; do unset "$name"; done
  # shellcheck disable=SC1091 # tracked helper, sourced at run time
  source "$root/.coding-friend/skills/cf-ship-custom/scripts/_release-materials.sh"
  # shellcheck disable=SC2034 # read by load_release_secrets
  REPO_ROOT="$main_checkout"
  load_release_secrets "${SECRET_NAMES[@]}" ||
    die "load_release_secrets failed: $mode needs all four release build variables (it never uses the dev dotenv file)"
  for name in "${SECRET_NAMES[@]}"; do
    [ -n "${!name:-}" ] || die "$name is empty after load_release_secrets"
    export "${name?}"
  done
}

case "$mode" in
  build-rc | build-release) load_release_vars ;;
  *) load_dev_vars ;;
esac

# --- check / clippy --------------------------------------------------------------
do_check() {
  echo "==> cargo xwin $mode --target $triple (lib and bins)"
  run_redacted cargo xwin "$mode" --locked --manifest-path src-tauri/Cargo.toml --target "$triple" --lib --bins ||
    die "cargo xwin $mode failed for $triple"
  echo "WIN OK $mode $arch"
}

# --- example ---------------------------------------------------------------------
do_example() {
  local name="${positional[0]}" exe
  exe="$target_dir/$triple/debug/examples/$name.exe"
  rm -f "$exe"
  echo "==> cargo xwin build --example $name --target $triple"
  run_redacted cargo xwin build --locked --manifest-path src-tauri/Cargo.toml --example "$name" --target "$triple" ||
    die "cargo xwin build --example $name failed for $triple"
  [ -f "$exe" ] || die "no $exe after the build"
  vm_preflight
  echo "==> copying $name.exe to $vm_label's Downloads"
  "${VMPAL[@]}" cp "$exe" "$vm:Downloads" 2>&1 | redact || die "copy to $vm_label failed"
  echo "WIN OK example $arch"
}

# --- test ------------------------------------------------------------------------
# Guest runner, shipped in the bundle. env!("CARGO_MANIFEST_DIR") bakes the Mac
# crate path into the tests, and Windows resolves "/Users/..." against the
# current drive's root: so a free drive letter is subst'ed to root\ (the crate
# dirs mirrored at their Mac paths, with the fixtures), and each executable
# runs with its cwd in its crate dir on that drive. The mapping lives in the
# logon session, so subst, the executables and subst /D run in this one exec.
# No ErrorActionPreference=Stop and no 2>&1 around the executables: Windows
# PowerShell turns native stderr into errors.
write_run_ps1() {
  cat >"$1" <<'PS1'
$run = $PSScriptRoot
function Say([string]$m) { [Console]::Out.WriteLine($m); [Console]::Out.Flush() }
Get-ChildItem -LiteralPath $run -Recurse -File | Unblock-File
$used = [System.IO.DriveInfo]::GetDrives() | ForEach-Object { $_.Name.Substring(0, 1) }
$letter = $null
foreach ($l in 'T', 'S', 'R', 'Q', 'P', 'O', 'N', 'M', 'L', 'K', 'J', 'I', 'H') {
  if (($used -notcontains $l) -and -not [System.IO.Directory]::Exists("${l}:\")) { $letter = $l; break }
}
if (-not $letter) { Say 'error: no free drive letter for subst'; exit 2 }
$drive = "${letter}:"
& subst.exe $drive (Join-Path $run 'root')
if ($LASTEXITCODE -ne 0) { Say "error: subst $drive failed"; exit 2 }
$failed = @()
try {
  foreach ($row in Get-Content -LiteralPath (Join-Path $run 'tests.tsv')) {
    if (-not $row) { continue }
    $exe, $crate = $row -split "`t", 2
    $cwd = $drive + $crate
    [void][System.IO.Directory]::CreateDirectory($cwd)
    Say "==> $exe (cwd $cwd)"
    $rc = -1
    try {
      $psi = New-Object System.Diagnostics.ProcessStartInfo
      $psi.FileName = Join-Path $run "bin\$exe"
      $psi.WorkingDirectory = $cwd
      $psi.UseShellExecute = $false
      $p = [System.Diagnostics.Process]::Start($psi)
      $p.WaitForExit()
      $rc = $p.ExitCode
    } catch {
      Say "error: could not run ${exe}: $($_.Exception.Message)"
    }
    Say "==> $exe exited with $rc"
    if ($rc -ne 0) { $failed += $exe }
  }
} finally {
  & subst.exe $drive /D | Out-Null
  # The data folders of `mock_app()` (src-tauri/src/test_support/mock_app.rs), of
  # earlier runs too. Exactly that name: the app's own folders are beside them.
  try {
    Get-ChildItem -LiteralPath $env:APPDATA -Directory -ErrorAction SilentlyContinue |
      Where-Object { $_.Name -match '^app\.memlore\.mock-app-[0-9]+-[0-9]+$' } |
      Remove-Item -Recurse -Force -ErrorAction SilentlyContinue
  } catch {
    Say "warning: mock app folders left in APPDATA: $($_.Exception.Message)"
  }
}
if ($failed.Count -gt 0) { Say "FAILED: $($failed -join ', ')"; exit 1 }
Say "all test executables passed"
exit 0
PS1
}

do_test() {
  # run, work and guest_dirty stay global: the EXIT trap reads them.
  local bundle list zip exe crate rel f n=0 rc=0
  local pkg_args=()
  [ -z "$package" ] || pkg_args=(-p "$package")
  run="mlt-$arch-$(date +%m%d%H%M%S)"
  work="$target_dir/windows-vm-stage/$run"
  bundle="$work/$run"
  list="$work/artifacts.tsv"
  zip="$work/$run.zip"
  guest_dirty=0
  rm -rf "$target_dir/windows-vm-stage"
  mkdir -p "$bundle/bin" "$bundle/root"
  cleanup_test() {
    if [ "$guest_dirty" -eq 1 ]; then
      echo "==> deleting the test bundle in $vm_label"
      guest_ps "Remove-Item -LiteralPath (Join-Path \$env:USERPROFILE 'Downloads\\$run.zip') -Force -ErrorAction SilentlyContinue; Remove-Item -LiteralPath '$GUEST_TEST\\$run' -Recurse -Force -ErrorAction SilentlyContinue" || true
    fi
    rm -rf "$work"
  }
  trap cleanup_test EXIT

  echo "==> cargo xwin test --no-run --target $triple${package:+ -p $package}"
  run_exe_filter "$list" cargo xwin test --locked --manifest-path src-tauri/Cargo.toml --no-run \
    --message-format=json --target "$triple" ${pkg_args[@]+"${pkg_args[@]}"} ||
    die "cargo xwin test --no-run failed for $triple"
  [ -s "$list" ] || die "cargo built no test executable"

  # Executables, and the tests.tsv the guest runner reads (name, crate dir).
  : >"$bundle/tests.tsv"
  while IFS=$'\t' read -r exe crate; do
    [ -f "$exe" ] || die "no test executable at $exe"
    cp "$exe" "$bundle/bin/"
    printf '%s\t%s\n' "$(basename "$exe")" "${crate//\//\\}" >>"$bundle/tests.tsv"
    n=$((n + 1))
  done <"$list"
  # Test executables that link ort load these from their folder.
  while IFS= read -r f; do cp "$f" "$bundle/bin/"; done < <(shipped_dlls "$arch")

  # Fixtures, mirrored at each crate dir's real build path below root/
  # (tracked and new untracked files alike).
  while IFS=$'\t' read -r exe crate; do
    case "$crate" in
      "$src_root") rel="" ;;
      "$src_root"/*) rel="${crate#"$src_root"/}/" ;;
      *) die "crate dir $crate is outside $src_root" ;;
    esac
    while IFS= read -r -d '' f; do
      [[ "$f" == "$rel"* ]] || continue
      [ -f "$f" ] || continue
      mkdir -p "$(dirname "$bundle/root$crate/${f#"$rel"}")"
      cp -p "$f" "$bundle/root$crate/${f#"$rel"}"
    done < <(git ls-files --cached --others --exclude-standard -z -- \
      ':(glob)src-tauri/tests/fixtures/**' ':(glob)src-tauri/crates/*/fixtures/**' \
      ':(glob)src-tauri/crates/*/tests/fixtures/**')
  done <"$list"
  write_run_ps1 "$bundle/run.ps1"
  echo "==> $n test executable(s), $(find "$bundle/root" -type f | wc -l | tr -d ' ') fixture file(s)"
  ditto -c -k --norsrc --noextattr --keepParent "$bundle" "$zip"

  vm_preflight
  echo "==> copying $run.zip to $vm_label's Downloads"
  guest_dirty=1
  guest_ps "New-Item -ItemType Directory -Force -Path '$GUEST_TEST' | Out-Null; Remove-Item -Path (Join-Path \$env:USERPROFILE 'Downloads\\mlt-*.zip') -Force -ErrorAction SilentlyContinue; Remove-Item -Path '$GUEST_TEST\\mlt-*' -Recurse -Force -ErrorAction SilentlyContinue" ||
    die "could not prepare $GUEST_TEST in $vm_label"
  "${VMPAL[@]}" cp "$zip" "$vm:Downloads" 2>&1 | redact || die "copy to $vm_label failed"
  guest_ps "tar.exe -xf (Join-Path \$env:USERPROFILE 'Downloads\\$run.zip') -C '$GUEST_TEST'; exit \$LASTEXITCODE" ||
    die "could not unpack $run.zip in $vm_label"

  echo "==> running the test executables in $vm_label ($GUEST_TEST\\$run)"
  "${VMPAL[@]}" exec "$vm" -- powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass \
    -File "$GUEST_TEST\\$run\\run.ps1" 2>&1 | redact || rc=$?
  [ "$rc" -eq 0 ] || die "Windows tests failed (exit $rc)"
  trap - EXIT
  cleanup_test
  echo "WIN OK test $arch"
}

# --- build-debug / build-rc / build-release ---------------------------------------
do_build() {
  local profile=release debug_args=() nsis_dir setups setup out exes name f
  local dlls=() names="" resources=""
  if [ "$mode" = build-debug ]; then
    profile=debug
    debug_args=(--debug)
  fi
  if [ "$mode" = build-rc ]; then
    if [ -n "${MEMLORE_UPDATE_ENDPOINT_TEST:-}" ]; then
      echo "==> MEMLORE_UPDATE_ENDPOINT_TEST: set (RC build)"
    else
      echo "==> MEMLORE_UPDATE_ENDPOINT_TEST: unset"
    fi
  fi
  # The bundler never clears this folder: an old setup.exe would pass the
  # checks below.
  nsis_dir="$target_dir/$triple/$profile/bundle/nsis"
  rm -rf "$nsis_dir"

  # NSIS only, through the config: on a macOS host the tauri CLI's --bundles
  # accepts the host's formats only (ios, app, dmg). The DLLs are bundle
  # resources at the install root, next to memlore.exe.
  while IFS= read -r f; do
    dlls+=("$f")
    name="$(basename "$f")"
    names+=" $name"
    resources+="${resources:+,}\"$f\":\"$name\""
  done < <(shipped_dlls "$arch")
  local config='{"bundle":{"targets":["nsis"],"createUpdaterArtifacts":false,"resources":{'"$resources"'}}}'
  echo "==> tauri build ${debug_args[*]+${debug_args[*]} }--runner cargo-xwin --target $triple (bundle targets [nsis], createUpdaterArtifacts off, next to memlore.exe:$names)"
  run_redacted bash scripts/tauri.sh build ${debug_args[@]+"${debug_args[@]}"} --runner cargo-xwin \
    --target "$triple" --config "$config" -- --locked ||
    die "tauri build failed for $triple"

  # Without nullglob an unmatched pattern stays literal: one entry that is a
  # file is the exactly-one check.
  setups=("$nsis_dir"/*-setup.exe)
  if [ "${#setups[@]}" -ne 1 ] || [ ! -f "${setups[0]}" ]; then
    die "expected exactly one *-setup.exe in $nsis_dir, found: ${setups[*]}"
  fi
  setup="${setups[0]}"

  if [ "$profile" = release ]; then
    # Each release build variable must be in the raw app exe (the setup.exe is
    # compressed). The value reaches grep through a pipe, never argv.
    exes=("$target_dir/$triple/release/"*.exe)
    if [ "${#exes[@]}" -ne 1 ] || [ ! -f "${exes[0]}" ]; then
      die "expected exactly one app exe in $target_dir/$triple/release/, found: ${exes[*]}"
    fi
    for name in "${SECRET_NAMES[@]}"; do
      grep -q -a -F -f <(printf '%s\n' "${!name}") "${exes[0]}" ||
        die "build variable $name is not in $(basename "${exes[0]}")"
      echo "==> build variable $name: present in $(basename "${exes[0]}")"
    done
  fi

  check_imports "$target_dir/$triple/$profile/memlore.exe" "${dlls[@]}"

  out="$OUT_BASE/$mode-$arch"
  rm -rf "$out"
  mkdir -p "$out"
  cp "$setup" "$out/"
  echo "==> setup: $out/$(basename "$setup")"
  echo "WIN OK $mode $arch"
}

case "$mode" in
  check | clippy) do_check ;;
  example) do_example ;;
  test) do_test ;;
  build-debug | build-rc | build-release) do_build ;;
esac
