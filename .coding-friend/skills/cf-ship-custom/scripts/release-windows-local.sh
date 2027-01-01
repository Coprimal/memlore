#!/usr/bin/env bash
# release-windows-local.sh — append the Windows installers to a published desktop
# release, then publish the Windows update feed. Runs locally on this Mac only.
#
#   bash …/release-windows-local.sh vX.Y.Z [--resume]
#   bash …/release-windows-local.sh vX.Y.Z --dry-run --ref <ref> [--resume]
#   bash …/release-windows-local.sh vX.Y.Z --store [--dry-run --ref <ref>]
#
#   (no flag)  Real run, from `main`, after macOS vX.Y.Z is published. Until the
#              first Windows feed is committed it refuses ("not armed") unless the
#              plan README has a line "STOP 1 approved: <date>" and the tag contains
#              its "Smoke-tested head: <sha>".
#   --dry-run  Builds and signs --ref; the version is the one in its
#              tauri.conf.json. Uploads, commits and pushes nothing. The 2
#              installers ARE signed with the real updater key.
#   --resume   Never builds or signs: reuses the signed set of an earlier run of
#              the same commit, and uploads only what is missing.
#   --store    Builds the unsigned Microsoft Store bundle and validates it, nothing
#              else: no release, updater key, feed, commit, push or upload. A real run
#              builds the tag with the identity in the WINDOWS_STORE_* repository
#              variables and also writes the .msixupload for Partner Center. With
#              --dry-run: --ref with a placeholder identity, for the sideload test.
#              The packing runs in the Windows VM: set MEMLORE_WIN_VM.
#
# Steps, in order. Nothing leaves this Mac before step 6:
#   1. Guards    armed, tag, version, published macOS release, clean `main`, then
#                pnpm install (the Tauri CLI that signs) and one dummy file signed
#                and verified before the long build.
#   2. Build     both arches cross-built on this Mac by scripts/windows/vm.sh
#                build-release --ref (a git archive of the commit, unsigned). No VM,
#                no GitHub Actions, no cloud fallback (Windows plan, Task 1.6).
#   3. Collect   the raw memlore.exe of each arch checked, the 2 setup.exe copied.
#   4. Sign      on this Mac, in a subshell; every .sig verified by minisign.
#   5. Feed      written and validated by scripts/update-feed.ts.
#   6. Append    `gh release upload` of the 4 Windows files, never an overwrite;
#                then the SmartScreen note in the release body.
#   7. Publish   commit and push website/updates/windows-latest.json, then wait
#                until https://memlore.app/updates/windows/latest.json serves it.
#
# A failure never touches macOS: upload_asset() is the only upload, and it
# refuses every name but the 4 Windows ones, so the macOS assets and latest.json
# cannot be written. A failure in steps 1-6 also leaves Windows users on their
# current feed.
#
# Work dir (durable, one per build):
#   ${MEMLORE_RELEASE_DIR:-/Volumes/Thi2TB/cargo-target/memlore-release}/windows/
#     vX.Y.Z/ | vX.Y.Z-dry-run/
#       build/        the setup.exe of each arch, as vm.sh wrote them
#       release/      2 setup.exe, 2 .sig, RELEASE-SHA256SUMS
#       COMMIT        the commit it was built from
#       notes.md windows-latest.json
#       store/        --store only: COMMIT, build/, Memlore_X.Y.Z.0.msixbundle and
#                     (real run) .msixupload. A fresh build of the NSIS append
#                     deletes vX.Y.Z/ with it: run --store after the append
#   .<that name>.lock/  held by the run that uses the work dir, until it ends
#
# The minisign key never enters a VM, an argument or the main shell. Setup and
# recovery: .github/release-setup.md, "Windows append".

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
SCRIPT_PATH="$SCRIPT_DIR/$(basename "${BASH_SOURCE[0]}")"
# The checkout that holds this script.
ROOT="$(cd "$SCRIPT_DIR/../../../.." && pwd -P)"

REPO="Coprimal/memlore"
FEED_PATH="website/updates/windows-latest.json"
FEED_URL="https://memlore.app/updates/windows/latest.json"
PLAN_DIR="docs/plans/2026-12-03-windows-desktop"
# The update test's feed port (Windows plan, Task 10.4): never in a release.
TEST_PORT=":8765/"
# The build variables vm.sh confirms in the raw exe.
BUILD_VARS=(GDRIVE_CLIENT_ID GDRIVE_CLIENT_SECRET GOOGLE_FONTS_API_KEY MEMLORE_MAPKIT_TOKEN)

# "<arch> <Rust target> <PE machine of memlore.exe>". The setup.exe itself is
# always an x86 NSIS stub (0x014c), so its machine says nothing.
ARCHES=(
  "arm64 aarch64-pc-windows-msvc 0xaa64"
  "x64 x86_64-pc-windows-msvc 0x8664"
)

# --store: the repository variables of the Partner Center identity (plan README,
# "STOP 3"), and the validator of the bundle.
STORE_VARS=(WINDOWS_STORE_IDENTITY_NAME WINDOWS_STORE_PUBLISHER
  WINDOWS_STORE_PUBLISHER_DISPLAY_NAME WINDOWS_STORE_PACKAGE_FAMILY_NAME)
MSIX_DIR="$ROOT/scripts/windows/msix"

tag="" version="" ref="" sha="" dir="" tmp="" pubkey=""
dry_run=0 resume=0 store=0
run_lock="" fail_note=""

die() {
  echo "Error: $*" >&2
  exit 1
}

step() {
  echo ""
  echo "==> $*"
}

usage() {
  [ $# -eq 0 ] || echo "Error: $*" >&2
  sed -n '5,7s/^# *//p' "$SCRIPT_PATH" >&2
  exit 2
}

cleanup() {
  local rc=$?
  [ -z "$run_lock" ] || rm -rf "$run_lock"
  [ -z "$tmp" ] || rm -rf "$tmp"
  [ "$rc" -eq 0 ] || [ -z "$fail_note" ] || printf '\n%s\n' "$fail_note" >&2
}

# ─── Names ────────────────────────────────────────────────────────────────────

# File name of the <arch> installer: the bundler's name, the release asset and
# assetName() in scripts/update-feed.ts are the same.
asset() { echo "Memlore_${version}_$1-setup.exe"; }

# The 2 installer names of this release, one per line.
setup_names() {
  local entry arch
  for entry in "${ARCHES[@]}"; do
    read -r arch _ <<<"$entry"
    asset "$arch"
  done
}

# The 4 files this script may upload: the installers and their .sig.
windows_assets() {
  local name
  while IFS= read -r name; do
    printf '%s\n%s.sig\n' "$name" "$name"
  done < <(setup_names)
}

# Is version $1 the same as or newer than $2?
version_ge() { [ "$(printf '%s\n' "$1" "$2" | sort -V | tail -n 1)" = "$1" ]; }

# ─── Signing ──────────────────────────────────────────────────────────────────

# Signs each file into <file>.sig. The only place that reads the updater key;
# the body is a subshell, so nothing outside inherits it, and `set +x` keeps it
# out of a trace. The Tauri CLI is called directly: through `pnpm tauri`, pnpm,
# the package.json script and scripts/tauri.sh would get the key too. (set -e is
# off in a function called with ||: every step says what to do on failure.)
sign_files() (
  { set +x; } 2>/dev/null
  tauri="$ROOT/node_modules/.bin/tauri"
  [ -x "$tauri" ] || { echo "missing: $tauri (run pnpm install in $ROOT)" >&2; exit 1; }
  key="$HOME/.tauri/memlore.key"
  [ -s "$key" ] || { echo "missing: $key" >&2; exit 1; }
  [ -f "$key.password" ] || { echo "missing: $key.password" >&2; exit 1; }
  TAURI_SIGNING_PRIVATE_KEY="$(<"$key")" || exit 1
  TAURI_SIGNING_PRIVATE_KEY_PASSWORD="$(<"$key.password")" || exit 1
  export TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PASSWORD
  cd "$ROOT" || exit 1
  for f in "$@"; do
    "$tauri" signer sign "$f" >/dev/null || exit 1
    [ -s "$f.sig" ] || { echo "no signature $f.sig" >&2; exit 1; }
  done
)

pubkey_at() {
  git -C "$ROOT" show "$1:src-tauri/tauri.conf.json" | jq -er .plugins.updater.pubkey ||
    die "could not read plugins.updater.pubkey from src-tauri/tauri.conf.json at $1"
}

# The updater public key of the committed config (what installed builds pin). The
# build of $1 must carry the same one.
load_pubkey() {
  local built
  pubkey="$(pubkey_at HEAD)" || exit 1
  built="$(pubkey_at "$1")" || exit 1
  [ "$built" = "$pubkey" ] || die "the updater public key at $1 is not the one at HEAD"
}

# Does the signature in minisign file $1 name the file $2? Tauri's signer writes
# "timestamp:<n><tab>file:<name>" as the trusted comment, which is signed too, so
# a signature made for another version or arch does not pass under this name.
names_file() {
  local comment pattern=$'^trusted comment: timestamp:[0-9]+\tfile:(.+)$'
  comment="$(sed -n 3p "$1")"
  [[ "$comment" =~ $pattern ]] && [ "${BASH_REMATCH[1]}" = "$2" ]
}

# Full check that $1.sig signs the bytes of $1 with the updater key, under its
# own file name. Tauri wraps the minisign key and signature in one more layer of
# base64. No key-id-only fallback: it would not prove that the signature covers
# this file.
verify_sig() {
  local d rc=0
  d="$(mktemp -d "$tmp/sig.XXXXXX")" || return 1
  {
    printf '%s' "$pubkey" | /usr/bin/base64 -D >"$d/key.pub" &&
      /usr/bin/base64 -D <"$1.sig" >"$d/file.minisig" &&
      minisign -Vq -p "$d/key.pub" -m "$1" -x "$d/file.minisig" &&
      names_file "$d/file.minisig" "$(basename "$1")"
  } || rc=1
  rm -rf "$d"
  if [ "$rc" = 0 ]; then
    echo "ok: signature of $(basename "$1")"
  else
    echo "error: $1.sig does not verify against the updater public key (minisign -V), or was made for another file name" >&2
  fi
  return "$rc"
}

# The Tauri CLI that gets the key is the one of pnpm-lock.yaml, not one left over
# from another branch.
install_tauri_cli() {
  (cd "$ROOT" && pnpm install --frozen-lockfile) || die "pnpm install --frozen-lockfile failed (pnpm-lock.yaml out of date?)"
  [ "$dry_run" = 1 ] || check_clean_tree
}

# Signs and verifies a dummy file exactly as the installers are.
probe_signing() {
  printf x >"$tmp/t.bin"
  sign_files "$tmp/t.bin" || die "signing the dummy file failed"
  verify_sig "$tmp/t.bin" || die "the dummy signature does not verify"
}

# This run's scratch folder. The path is explicit: a bare `mktemp -d` ignores
# TMPDIR on macOS.
make_tmp() { tmp="$(mktemp -d "${TMPDIR:-/tmp}/memlore-release-windows.XXXXXX")"; }

require_tools() {
  local cmd
  for cmd in "$@"; do
    command -v "$cmd" >/dev/null 2>&1 || die "$cmd not found on PATH"
  done
}

# ─── Step 1: guards ───────────────────────────────────────────────────────────

# docs/ is untracked, so the plan is in the main checkout, not in a worktree.
main_checkout() {
  local common
  common="$(git -C "$ROOT" rev-parse --path-format=absolute --git-common-dir)" || return 1
  dirname "$common"
}

# The first thing a real run does: local reads only, before the tag check, any
# GitHub call and any build. A tracked feed means Windows has shipped, in any
# clone or worktree. Before that, the owner's approval and the smoke-tested head
# in the plan README are required.
check_armed() {
  local readme smoke
  if git -C "$ROOT" cat-file -e "HEAD:$FEED_PATH" 2>/dev/null; then
    echo "armed: $FEED_PATH is tracked at HEAD"
    return 0
  fi
  readme="$(main_checkout)/$PLAN_DIR/README.md" || die "not a git checkout: $ROOT"
  if [ ! -f "$readme" ] || ! grep -qE '^STOP 1 approved: [0-9]{4}-[0-9]{2}-[0-9]{2}' "$readme"; then
    die "not armed: STOP 1 not approved
(no $FEED_PATH at HEAD, and no line \"STOP 1 approved: <yyyy-mm-dd>\" in $readme)"
  fi
  smoke="$(sed -nE 's/^Smoke-tested head: ([0-9a-f]{40})[[:space:]]*$/\1/p' "$readme")"
  [[ "$smoke" =~ ^[0-9a-f]{40}$ ]] ||
    die "not armed: $readme needs exactly one line \"Smoke-tested head: <40-digit sha>\""
  git -C "$ROOT" merge-base --is-ancestor "$smoke" "refs/tags/$tag" 2>/dev/null ||
    die "not armed: $tag does not contain the smoke-tested head $smoke (or is not a tag in this clone)"
  echo "armed: STOP 1 is approved and $tag contains the smoke-tested head"
}

# Every fetch and push URL of origin is this repository on GitHub, nothing else.
check_origin() {
  local fetch push url
  fetch="$(git -C "$ROOT" remote get-url --all origin)" || die "no git remote origin"
  push="$(git -C "$ROOT" remote get-url --push --all origin)" || die "no push URL for origin"
  while IFS= read -r url; do
    case "$url" in
      "git@github.com:$REPO.git" | "https://github.com/$REPO" | "https://github.com/$REPO.git" | \
        "ssh://git@github.com/$REPO" | "ssh://git@github.com/$REPO.git") ;;
      # Printed without a user name or token an https URL may carry.
      *) die "origin has the URL '$(sed -E 's#(://)[^/@]*@#\1***@#' <<<"$url")', which is not $REPO on GitHub" ;;
    esac
  done <<<"$fetch
$push"
}

# A real run works on `main` (the append commits the feed there), never on a
# detached HEAD or inside a rebase.
check_on_main() {
  local branch name path
  branch="$(git -C "$ROOT" symbolic-ref --quiet --short HEAD || echo "a detached HEAD")"
  [ "$branch" = main ] || die "$ROOT is on $branch: a real run needs main (git checkout main)"
  for name in rebase-merge rebase-apply; do
    path="$(git -C "$ROOT" rev-parse --path-format=absolute --git-path "$name")" || die "git rev-parse failed in $ROOT"
    [ ! -e "$path" ] || die "a rebase is in progress in $ROOT: finish or abort it first"
  done
}

# Prints what is changed, staged or untracked in the checkout, outside the plan
# folder (autopilot flips its own progress there).
uncommitted() {
  git -C "$ROOT" status --porcelain --untracked-files=normal -- . ":(exclude)$PLAN_DIR"
}

# A dry run may have them: the build is a git archive of --ref.
note_uncommitted() {
  local changed
  changed="$(uncommitted)" || die "git status failed in $ROOT"
  [ -z "$changed" ] || echo "note: $ROOT has uncommitted changes; they are not in the build, but the scripts run as they are on disk"
}

check_clean_tree() {
  local changed
  changed="$(uncommitted)" || die "git status failed in $ROOT"
  [ -z "$changed" ] || die "uncommitted changes in $ROOT: commit them, or move them out of the way:
$changed"
}

# The checkout is the published main, so it can take the feed commit. Run before
# the long build (--store too), right before the first upload, and right before the
# commit.
check_checkout() {
  check_origin
  check_on_main
  check_clean_tree
  git -C "$ROOT" fetch origin || die "git fetch origin failed"
  [ "$(git -C "$ROOT" rev-parse HEAD)" = "$(git -C "$ROOT" rev-parse origin/main)" ] ||
    push_failed "HEAD is not origin/main in $ROOT"
}

# The local tag is the one on origin (read-only).
check_tag_on_origin() {
  local remote
  remote="$(git -C "$ROOT" ls-remote --tags origin "refs/tags/$tag" | awk '{ print $1; exit }')" ||
    die "could not read the tags of origin"
  [ "$remote" = "$(git -C "$ROOT" rev-parse "refs/tags/$tag")" ] ||
    die "tag $tag on origin (${remote:-missing}) differs from the local tag"
}

guard_tag() {
  sha="$(git -C "$ROOT" rev-parse -q --verify "refs/tags/$tag^{commit}")" || die "tag $tag does not exist locally"
  check_checkout
  check_tag_on_origin
  git -C "$ROOT" merge-base --is-ancestor "$sha" origin/main || die "$tag is not on origin/main"
}

version_at() {
  git -C "$ROOT" show "$1:src-tauri/tauri.conf.json" | jq -er .version ||
    die "could not read the version of $1"
}

# Is $1 the macOS feed of version $2, with exactly its 6 darwin keys?
macos_feed_ok() {
  python3 -I - "$1" "$2" <<'PY'
import json, sys
path, version = sys.argv[1:]
with open(path, encoding="utf-8") as f:
    feed = json.load(f)
expected = {"darwin-aarch64", "darwin-x86_64", "darwin-universal",
            "darwin-aarch64-app", "darwin-x86_64-app", "darwin-universal-app"}
if set(feed["platforms"]) != expected:
    sys.exit("latest.json platforms are %s, expected %s" % (sorted(feed["platforms"]), sorted(expected)))
if feed["version"] != version:
    sys.exit("latest.json is for version %s, expected %s" % (feed["version"], version))
for key, entry in feed["platforms"].items():
    if not entry.get("signature") or not entry.get("url"):
        sys.exit("latest.json %s has an empty signature or url" % key)
PY
}

# Reads latest.json of the release, never writes it.
check_macos_feed() {
  rm -f "$tmp/latest.json"
  gh release download "$tag" -R "$REPO" -p latest.json -D "$tmp" ||
    die "release $tag has no latest.json: macOS publishes first"
  macos_feed_ok "$tmp/latest.json" "$version" || die "latest.json of $tag is not the macOS feed of $version"
  echo "ok: latest.json of $tag has its 6 darwin keys"
}

# macOS first: vX is published (no draft, no prerelease) with its own feed.
guard_release() {
  local json
  json="$(gh release view "$tag" -R "$REPO" --json isDraft,isPrerelease)" ||
    die "no release $tag on $REPO: macOS publishes first"
  jq -e '.isDraft == false and .isPrerelease == false' <<<"$json" >/dev/null ||
    die "release $tag is a draft or a prerelease: macOS publishes first"
  check_macos_feed
}

# Writes the feed committed at HEAD to $1; fails when there is none.
committed_feed() {
  git -C "$ROOT" cat-file -e "HEAD:$FEED_PATH" 2>/dev/null || return 1
  git -C "$ROOT" show "HEAD:$FEED_PATH" >"$1" || die "could not read $FEED_PATH at HEAD"
}

guard_feed_version() {
  local current
  committed_feed "$tmp/committed.json" || return 0
  current="$(jq -er .version "$tmp/committed.json")" || die "$FEED_PATH has no version"
  version_ge "$version" "$current" || die "the Windows feed is already at $current: $tag would be a downgrade"
}

# The names of our 4 files that are already on the release, one per line.
assets_on_release() {
  local names name
  names="$(gh release view "$tag" -R "$REPO" --json assets --jq '.assets[].name')" ||
    die "could not list the assets of $tag"
  while IFS= read -r name; do
    if grep -qxF -- "$name" <<<"$names"; then printf '%s\n' "$name"; fi
  done < <(windows_assets)
}

# ─── The signed set (release/) ────────────────────────────────────────────────

write_manifest() {
  local names
  mapfile -t names < <(windows_assets)
  # Written last and moved in place: its presence means the set is complete.
  (cd "$1" && shasum -a 256 "${names[@]}" >.sums && mv .sums RELEASE-SHA256SUMS)
}

# Is $1 a complete, unchanged and correctly signed set of exactly our 4 files?
signed_set_ok() {
  local name
  [ -f "$1/RELEASE-SHA256SUMS" ] || return 1
  [ "$(awk '{ print $2 }' "$1/RELEASE-SHA256SUMS" | LC_ALL=C sort)" = "$(windows_assets | LC_ALL=C sort)" ] || return 1
  (cd "$1" && shasum -a 256 -c RELEASE-SHA256SUMS) || return 1
  while IFS= read -r name; do
    verify_sig "$1/$name" || return 1
  done < <(setup_names)
}

# The set in $dir was built from the commit this run releases.
check_built_commit() {
  local built="no recorded commit"
  [ ! -f "$dir/COMMIT" ] || built="$(<"$dir/COMMIT")"
  [ "$built" = "$sha" ] ||
    die "the set in $dir was built from $built, not from $sha: it needs a rebuild. Delete that dir, then re-run without --resume"
}

resume_signed_set() {
  [ -e "$dir/release/RELEASE-SHA256SUMS" ] ||
    die "nothing to resume: no signed set in $dir/release; re-run without --resume"
  check_built_commit
  signed_set_ok "$dir/release" || die "the signed set in $dir/release is damaged; delete $dir, then re-run without --resume"
  echo "reusing the signed set in $dir; no build"
}

# Before the long build: a rebuild is never byte-identical, so it could only
# fail against assets that are already public.
guard_fresh_build() {
  local present
  if [ -e "$dir/release/RELEASE-SHA256SUMS" ]; then
    check_built_commit
    ! feed_is_pushed || die "$tag is already built and signed in $dir, and the feed on main names $version; re-run with --resume"
    die "$tag is already built and signed in $dir; re-run with --resume, or delete the dir to rebuild"
  fi
  ! feed_is_pushed ||
    die "the feed on main already names $version, but its signed set is not in $dir. Do not delete the assets of $tag: a rebuild cannot replace them. See .github/release-setup.md, \"When a run fails\""
  present="$(assets_on_release)" || exit 1
  [ -z "$present" ] || die "$tag already has Windows assets, but their signed set is not in $dir.
If $FEED_URL does not name $version, delete them (gh release delete-asset $tag <name> -R $REPO --yes), then re-run. On $tag:
$present"
}

# One run per work dir, from here to its end. mkdir is atomic, so only one run
# can create the folder.
lock_work_dir() {
  local lock owner pid
  lock="$(dirname "$dir")/.$(basename "$dir").lock"
  mkdir -p "$(dirname "$dir")" || die "cannot create $(dirname "$dir") (is Thi2TB mounted?)"
  if ! mkdir "$lock" 2>/dev/null; then
    owner="$(cat "$lock/owner" 2>/dev/null)" || owner="no owner recorded"
    pid="$(sed -n 's/^pid=//p' <<<"$owner")"
    if [ -n "$pid" ] && ps -p "$pid" >/dev/null 2>&1; then
      die "another run uses $dir (${owner//$'\n'/, }). Wait for it; nothing was changed"
    fi
    die "$lock is left over from a run that is gone (${owner//$'\n'/, }). Nothing was changed; delete that folder, then run again"
  fi
  run_lock="$lock"
  printf 'pid=%s\nstarted=%s\n' "$$" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" >"$lock/owner"
}

# ─── Steps 2 and 3: build and collect ─────────────────────────────────────────

# The machine field of PE file $1, as 0xaa64 (ARM64) or 0x8664 (x64).
pe_machine() {
  python3 -I - "$1" <<'PY'
import struct, sys
with open(sys.argv[1], "rb") as f:
    head = f.read(64)
    if len(head) < 64 or head[:2] != b"MZ":
        sys.exit("not a PE file: " + sys.argv[1])
    f.seek(struct.unpack_from("<I", head, 0x3C)[0])
    pe = f.read(6)
if len(pe) < 6 or pe[:4] != b"PE\0\0":
    sys.exit("not a PE file: " + sys.argv[1])
print("0x%04x" % struct.unpack_from("<H", pe, 4)[0])
PY
}

# True only when grep read the whole file and did not find the test port.
no_test_port() {
  local rc=0
  grep -qaF -- "$TEST_PORT" "$1" || rc=$?
  [ "$rc" -eq 1 ]
}

# The raw app exe, not the compressed setup.exe: arch and update endpoint (the
# live Windows feed, and not the update test's).
check_raw_exe() {
  local got
  [ -f "$1" ] || die "no raw app exe at $1"
  got="$(pe_machine "$1")" || die "could not read the PE header of $1"
  [ "$got" = "$2" ] || die "$1 has PE machine $got, expected $2"
  no_test_port "$1" || die "$1 contains '$TEST_PORT', the update test's endpoint (or could not be read): it is never signed"
  grep -qaF -- "$FEED_URL" "$1" || die "$1 does not contain $FEED_URL (or could not be read): it is never signed"
  echo "ok: $1 is $got, updates from $FEED_URL, no test endpoint"
}

# What vm.sh must have printed for arch $2 of commit $sha: its release build ended
# well, and every build variable was found in the raw exe.
check_build_output() {
  local line var
  local lines=("WIN OK build-release $2")
  for var in "${BUILD_VARS[@]}"; do lines+=("==> build variable $var: present in memlore.exe"); done
  for line in "${lines[@]}"; do
    [ "$(grep -cxF -- "$line" <<<"$1")" = 1 ] || die "the $2 build did not print \"$line\" exactly once"
  done
}

# The folder vm.sh unpacked commit $sha into, from its own output in $1.
archive_dir() {
  local src
  src="$(sed -n "s/^==> git archive $sha ($sha) into //p" <<<"$1")"
  [ -n "$src" ] && [ -d "$src" ] || return 1
  printf '%s\n' "$src"
}

# The tree $1 that vm.sh built still has every file of $sha unchanged: another
# vm.sh --ref run would have replaced it. A scratch index, never the real one.
check_archive() {
  local changed gitdir cmd
  gitdir="$(git -C "$ROOT" rev-parse --absolute-git-dir)" || die "git rev-parse failed in $ROOT"
  cmd=(env "GIT_INDEX_FILE=$tmp/archive.idx" git --git-dir="$gitdir" --work-tree="$1" -C "$1")
  rm -f "$tmp/archive.idx"
  "${cmd[@]}" read-tree "$sha" || die "git read-tree $sha failed"
  changed="$("${cmd[@]}" diff --name-only)" || die "git diff failed in $1"
  [ -z "$changed" ] || die "the build tree $1 is not $sha:
$changed"
}

# Builds arch $1 and leaves its setup.exe in $dir/build. vm.sh loads the release
# build variables itself and redacts its output, which is shown live and kept in
# memory only: it asks not to be written to a log.
build_arch() {
  local arch="$1" triple="$2" machine="$3" out src
  exec 3>&1
  # The commit, not the name: a branch or HEAD may move between the two builds.
  out="$(MEMLORE_WIN_OUT="$dir/build" caffeinate -i bash "$ROOT/scripts/windows/vm.sh" \
    build-release --arch "$arch" --ref "$sha" 2>&1 | tee /dev/fd/3)" || die "the $arch build failed (its output is above)"
  exec 3>&-
  check_build_output "$out" "$arch"
  src="$(archive_dir "$out")" || die "vm.sh did not print the folder it built $sha in"
  check_archive "$src"
  check_raw_exe "$(dirname "$src")/target/$triple/release/memlore.exe" "$machine"
  # The next vm.sh --ref run may replace that file, and --store packs it.
  [ "$store" = 0 ] || cp "$(dirname "$src")/target/$triple/release/memlore.exe" "$dir/build/build-release-$arch/" ||
    die "could not copy the $arch memlore.exe"
  [ -f "$dir/build/build-release-$arch/$(asset "$arch")" ] ||
    die "the $arch build left no $(asset "$arch") in $dir/build/build-release-$arch"
}

build_installers() {
  local entry arch triple machine
  for entry in "${ARCHES[@]}"; do
    read -r arch triple machine <<<"$entry"
    # vm.sh runs from this checkout, whatever the ref is.
    [ "$dry_run" = 1 ] || check_clean_tree
    build_arch "$arch" "$triple" "$machine"
  done
}

collect_release() {
  local entry arch
  mkdir "$dir/release"
  for entry in "${ARCHES[@]}"; do
    read -r arch _ <<<"$entry"
    cp "$dir/build/build-release-$arch/$(asset "$arch")" "$dir/release/"
  done
}

# ─── Step 4: sign ─────────────────────────────────────────────────────────────

sign_release() {
  local names name entry arch
  mapfile -t names < <(setup_names)
  sign_files "${names[@]/#/$dir/release/}" || die "signing failed"
  for entry in "${ARCHES[@]}"; do
    read -r arch _ <<<"$entry"
    cmp "$dir/build/build-release-$arch/$(asset "$arch")" "$dir/release/$(asset "$arch")" ||
      die "$(asset "$arch") in $dir/release is not the one that was built"
  done
  for name in "${names[@]}"; do
    verify_sig "$dir/release/$name" || die "a new signature does not verify"
  done
  write_manifest "$dir/release" || die "could not write RELEASE-SHA256SUMS"
}

# ─── Step 5: feed ─────────────────────────────────────────────────────────────

update_feed() { node --experimental-strip-types "$ROOT/scripts/update-feed.ts" "$@"; }

# The release body $2 with (append) or without (strip) our SmartScreen note,
# written to $3. The note sits between two HTML comments, so a second append
# replaces it and the feed's notes never carry it.
install_note() {
  python3 -I - "$1" "$2" "$3" "$version" <<'PY'
import re, sys
mode, source, target, version = sys.argv[1:]
START, END = "<!-- memlore-windows-install -->", "<!-- /memlore-windows-install -->"
with open(source, encoding="utf-8") as f:
    body = f.read()
body = re.sub(r"\s*" + re.escape(START) + ".*?" + re.escape(END), "", body, flags=re.DOTALL).strip()
if START in body or END in body:
    sys.exit("the Windows install note in the release body is damaged: remove it by hand")
if mode == "append":
    body += "\n\n" + "\n".join([
        START,
        "### Installing on Windows",
        "",
        "`Memlore_%s_x64-setup.exe` is for PCs with an Intel or AMD processor, "
        "`Memlore_%s_arm64-setup.exe` for Windows on ARM." % (version, version),
        "",
        "The installers have no Microsoft code-signing certificate yet, so Windows SmartScreen may say "
        "\"Windows protected your PC\". Choose **More info**, then **Run anyway**.",
        END,
    ])
with open(target, "w", encoding="utf-8") as f:
    f.write(body.strip() + "\n")
PY
}

# Independent of update-feed.ts: feed $1 has exactly the 4 Windows keys, each with
# the URL of its installer and the .sig that goes on the release (folder $2).
assert_feed() {
  python3 -I - "$1" "$2" "$version" "https://github.com/$REPO/releases/download" <<'PY'
import json, sys
path, release, version, base = sys.argv[1:]
with open(path, encoding="utf-8") as f:
    feed = json.load(f)
arch_of = {"windows-x86_64-nsis": "x64", "windows-x86_64": "x64",
           "windows-aarch64-nsis": "arm64", "windows-aarch64": "arm64"}
if set(feed) != {"version", "notes", "pub_date", "platforms"}:
    sys.exit("feed keys are %s" % sorted(feed))
if feed["version"] != version:
    sys.exit("feed version is %s, expected %s" % (feed["version"], version))
if set(feed["platforms"]) != set(arch_of):
    sys.exit("feed platforms are %s, expected %s" % (sorted(feed["platforms"]), sorted(arch_of)))
for key, arch in arch_of.items():
    name = "Memlore_%s_%s-setup.exe" % (version, arch)
    with open("%s/%s.sig" % (release, name), encoding="ascii") as f:
        signature = f.read().strip()
    if not signature or feed["platforms"][key] != {
        "signature": signature, "url": "%s/v%s/%s" % (base, version, name)}:
        sys.exit("feed entry %s does not match %s" % (key, name))
PY
}

# generate keeps the pub_date of a --previous of the same version, so a resumed
# feed is byte-identical to the one that is committed.
make_feed() {
  local feed="$dir/windows-latest.json" previous=()
  if [ "$dry_run" = 1 ]; then
    # Never the committed feed: one of the same version has other notes.
    echo "dry run" >"$dir/notes.md"
    if [ "$resume" = 1 ] && [ -f "$feed" ]; then previous=(--previous "$feed"); fi
  else
    if committed_feed "$tmp/committed.json"; then previous=(--previous "$tmp/committed.json"); fi
    if [ "${#previous[@]}" -gt 0 ] && [ "$(jq -r .version "$tmp/committed.json")" = "$version" ]; then
      # Already committed: an edit of the release body since then must not matter.
      jq -j .notes "$tmp/committed.json" >"$dir/notes.md" || die "$FEED_PATH has no notes"
    else
      gh release view "$tag" -R "$REPO" --json body -q .body >"$tmp/body.md" || die "could not read the notes of $tag"
      install_note strip "$tmp/body.md" "$dir/notes.md" || die "could not read the notes of $tag"
    fi
  fi
  update_feed generate --os windows --tag "v$version" --assets "$dir/release" "${previous[@]}" \
    --notes "$dir/notes.md" --out "$feed" || die "could not generate the feed"
  update_feed validate --os windows "$feed" || die "the generated feed is not valid"
  assert_feed "$feed" "$dir/release" || die "the feed does not match the signed set"
}

# Dry run only: makes the feed commit without HEAD, a ref or the real index, and
# checks that it changes exactly the feed. The dangling commit is left to git gc.
rehearse_commit() {
  local idx="$tmp/idx" base blob tree commit changed
  base="$(git -C "$ROOT" rev-parse HEAD)" || die "git rev-parse HEAD failed"
  blob="$(git -C "$ROOT" hash-object -w --no-filters -- "$1")" || die "git hash-object failed"
  GIT_INDEX_FILE="$idx" git -C "$ROOT" read-tree "$base" || die "git read-tree failed"
  GIT_INDEX_FILE="$idx" git -C "$ROOT" update-index --add --cacheinfo "100644,$blob,$FEED_PATH" ||
    die "git update-index failed"
  tree="$(GIT_INDEX_FILE="$idx" git -C "$ROOT" write-tree)" || die "git write-tree failed"
  commit="$(git -C "$ROOT" commit-tree "$tree" -p "$base" -m "chore(release): windows feed v$version")" ||
    die "git commit-tree failed"
  changed="$(git -C "$ROOT" diff --no-renames --name-only "$base" "$commit")" || die "git diff failed"
  [ "$changed" = "$FEED_PATH" ] || die "the rehearsed commit changes: ${changed:-nothing}; expected only $FEED_PATH"
  git -C "$ROOT" show "$commit:$FEED_PATH" | cmp -s - "$1" || die "the rehearsed commit does not hold the feed"
  echo "ok: rehearsed commit $commit on $base changes only $FEED_PATH"
}

# ─── Step 6: append (writes to the GitHub release) ────────────────────────────

expected_sha() { awk -v n="$1" '$2 == n { print $1 }' "$dir/release/RELEASE-SHA256SUMS"; }

# Does the feed on origin/main already name this version? Then users may be
# downloading its installers, and no asset of this release may be deleted.
feed_is_pushed() {
  [ "$(git -C "$ROOT" show "origin/main:$FEED_PATH" 2>/dev/null | jq -r .version 2>/dev/null)" = "$version" ]
}

# What to do after a failed upload or download of asset $1.
asset_hint() {
  if feed_is_pushed; then
    echo "The committed feed already names $version, so $1 must not be deleted: check the network, then re-run with --resume"
  else
    echo "If $FEED_URL does not name $version and its upload was cut short, delete that one asset (gh release delete-asset $tag $1 -R $REPO --yes), then re-run with --resume"
  fi
}

# The only `gh release upload`. Refuses any name but our 4, so it can never
# write latest.json or a macOS asset. No --clobber: gh refuses an existing name.
upload_asset() {
  grep -qxF -- "$1" <<<"$(windows_assets)" || die "refusing to upload $1: not a Windows asset of $tag"
  gh release upload "$tag" "$dir/release/$1" -R "$REPO" || die "uploading $1 failed. $(asset_hint "$1")"
}

# Downloads $1 from the release and compares it with the signed set.
check_uploaded() {
  local got
  gh release download "$tag" -R "$REPO" -p "$1" -D "$tmp/back" || die "downloading $1 from $tag failed. $(asset_hint "$1")"
  got="$(shasum -a 256 "$tmp/back/$1" | awk '{ print $1 }')"
  rm -f "$tmp/back/$1"
  if [ "$got" != "$(expected_sha "$1")" ]; then
    ! feed_is_pushed ||
      die "$1 on $tag has SHA256 $got, not the signed set's, and the committed feed already names $version. Do not delete or replace it: find out why it differs first"
    die "$1 on $tag has SHA256 $got, not the signed set's. It is never overwritten. $(asset_hint "$1")"
  fi
  echo "ok: $1 on $tag matches"
}

# Everything on the release that is not ours, to prove it did not change.
other_assets() {
  gh release view "$tag" -R "$REPO" --json assets \
    --jq '.assets[] | select(.name | test("-setup\\.exe(\\.sig)?$") | not) | "\(.name) \(.id) \(.size) \(.digest)"' |
    LC_ALL=C sort
}

append_assets() {
  local present before after name
  before="$(other_assets)" || die "could not list the assets of $tag"
  present="$(assets_on_release)" || exit 1
  mkdir "$tmp/back"
  # Everything already there is compared before anything is uploaded.
  while IFS= read -r name; do
    [ -z "$name" ] || check_uploaded "$name"
  done <<<"$present"
  while IFS= read -r name; do
    if grep -qxF -- "$name" <<<"$present"; then continue; fi
    upload_asset "$name"
    check_uploaded "$name"
  done < <(windows_assets)
  after="$(other_assets)" || die "could not list the assets of $tag"
  [ "$before" = "$after" ] || die "an asset of $tag that is not a Windows one changed during the append (not by this script); before:
$before
after:
$after"
  echo "ok: 4 Windows files on $tag; every other asset is unchanged"
}

append_install_note() {
  gh release view "$tag" -R "$REPO" --json body -q .body >"$tmp/body.md" || die "could not read the notes of $tag"
  install_note append "$tmp/body.md" "$tmp/body-new.md" || die "could not add the install note to the notes of $tag"
  if [ "$(<"$tmp/body.md")" = "$(<"$tmp/body-new.md")" ]; then
    echo "ok: the notes of $tag already have the SmartScreen note"
    return 0
  fi
  gh release edit "$tag" -R "$REPO" --notes-file "$tmp/body-new.md" >/dev/null ||
    die "could not add the SmartScreen note to the notes of $tag"
  echo "ok: SmartScreen note added to the notes of $tag"
}

# ─── Step 7: publish the feed (writes to origin/main) ─────────────────────────

# Commit $1 is the only one that origin/main lacks, sits on top of it, touches
# only the feed, and holds exactly the validated feed of this work dir.
feed_commit_ok() {
  git -C "$ROOT" merge-base --is-ancestor origin/main "$1" &&
    [ "$(git -C "$ROOT" rev-list origin/main..HEAD)" = "$1" ] &&
    [ "$(git -C "$ROOT" diff --no-renames --name-only origin/main "$1")" = "$FEED_PATH" ] &&
    [ -f "$dir/windows-latest.json" ] &&
    git -C "$ROOT" show "$1:$FEED_PATH" >"$tmp/pushed-feed.json" &&
    cmp -s "$tmp/pushed-feed.json" "$dir/windows-latest.json"
}

# Stops with $1 and what there is to push. Only a commit that passes the checks
# above gets a push command, and that command names the commit: a plain push would
# publish whatever else is on main.
push_failed() {
  local head
  head="$(git -C "$ROOT" rev-parse HEAD)" || die "$1"
  if feed_commit_ok "$head"; then
    die "$1. The Windows feed commit is local only. In $ROOT run:
  git push --no-follow-tags origin $head:refs/heads/main
then re-run with --resume"
  fi
  echo "Commits in $ROOT that are not on origin/main:" >&2
  git -C "$ROOT" log origin/main..HEAD --oneline >&2 || true
  die "$1. main and origin/main differ by more than one valid feed commit (none listed: main is only behind). Nothing was pushed; pull or push main by hand until both are equal, then re-run"
}

note_feed_pushed() {
  fail_note="The Windows files are on $tag and the feed commit is pushed, but the live feed is not confirmed.
Once the website deploy is fine: bash $SCRIPT_PATH $tag --resume"
}

# Commits exactly the feed and pushes exactly that commit.
publish_feed() {
  local t0 feed_sha
  check_checkout
  guard_feed_version
  if cmp -s "$dir/windows-latest.json" "$ROOT/$FEED_PATH"; then
    echo "$FEED_PATH is already committed"
    note_feed_pushed
    return 0
  fi
  mkdir -p "$ROOT/${FEED_PATH%/*}"
  cp "$dir/windows-latest.json" "$ROOT/$FEED_PATH"
  # The file is new and untracked on the first Windows release.
  if ! git -C "$ROOT" add -- "$FEED_PATH" ||
    ! git -C "$ROOT" commit -m "chore(release): windows feed $tag" -- "$FEED_PATH"; then
    die "committing the feed failed; undo the change of $FEED_PATH in $ROOT, then re-run with --resume"
  fi
  feed_sha="$(git -C "$ROOT" rev-parse HEAD)"
  # Another session may commit in this checkout at any time.
  feed_commit_ok "$feed_sha" ||
    push_failed "the commit to push is not exactly the validated feed (another commit on main, or a changed feed file)"
  # 30 s early: the clocks of this Mac and GitHub may differ.
  t0="$(date -u -v-30S +%Y-%m-%dT%H:%M:%SZ)"
  if ! git -C "$ROOT" push --no-follow-tags origin "$feed_sha:refs/heads/main"; then
    git -C "$ROOT" fetch origin || true
    # GitHub may have taken the push although its answer was lost.
    [ "$(git -C "$ROOT" rev-parse origin/main 2>/dev/null)" = "$feed_sha" ] || push_failed "git push failed"
  fi
  note_feed_pushed
  wait_deploy "$feed_sha" "$t0"
}

# Waits for the one website deploy that the push of $1 (after $2) started.
wait_deploy() {
  local ids="" i
  for ((i = 0; i < 24; i++)); do
    ids="$(gh run list -R "$REPO" -w deploy-website.yml --json databaseId,headSha,createdAt,event |
      jq -r --arg sha "$1" --arg t0 "$2" \
        '.[] | select(.event == "push" and .headSha == $sha and .createdAt > $t0) | .databaseId')" || ids=""
    [ -z "$ids" ] || break
    sleep 5
  done
  [[ "$ids" =~ ^[0-9]+$ ]] || die "expected one deploy-website.yml run for $1, found: ${ids:-none}"
  gh run watch "$ids" -R "$REPO" --exit-status || die "the website deploy $ids failed"
}

# The CDN can serve the previous feed for some minutes after a deploy.
check_live_feed() {
  local i
  for ((i = 0; i < 60; i++)); do
    if curl -fsSL --max-time 20 -o "$tmp/live.json" "$FEED_URL" && cmp -s "$tmp/live.json" "$dir/windows-latest.json"; then
      echo "ok: $FEED_URL serves $version"
      return 0
    fi
    sleep 15
  done
  die "$FEED_URL does not serve the committed feed after 15 minutes"
}

# ─── --store ──────────────────────────────────────────────────────────────────

# The Partner Center identity. All four variables must be set, although the
# package family name is not in the manifest: a partly set identity is a mistake.
# Sets $identity of run_store from the first three of STORE_VARS, in that order.
store_identity() {
  local name value values=()
  for name in "${STORE_VARS[@]}"; do
    value="$(gh variable get "$name" -R "$REPO")" ||
      die "could not read the repository variable $name of $REPO (not set yet? plan README, \"STOP 3\"); nothing was built"
    [ -n "${value//[[:space:]]/}" ] || die "the repository variable $name of $REPO is empty; nothing was built"
    values+=("$value")
  done
  identity=("${values[@]:0:3}")
}

# Exclusive: main() calls it before the arming check and returns, so none of the
# uploads, commits or pushes of the append can run. Of its guards, a real run takes
# only guard_tag, which reads origin and never the release.
run_store() {
  # Name, publisher and publisher display name.
  local identity=("MemloreDevStore" "CN=Memlore Dev Store" "Memlore Dev Store")
  local min_file="$MSIX_DIR/min-windows-build.txt" bundle head valid=1
  require_tools git jq pnpm python3 caffeinate ditto
  if [ "$dry_run" = 1 ]; then
    resolve_dry_run_ref
    note_uncommitted
    echo "note: the manifest template, its assets and the validator come from $ROOT, not from $ref"
    # Test only: the validator must refuse a missing or higher minimum.
    min_file="${MEMLORE_MIN_WINDOWS_BUILD_FILE:-$min_file}"
  else
    [[ "$version" != 0.* ]] ||
      die "the Microsoft Store refuses a package version that starts with 0, so $version.0 cannot be submitted: the owner decides the Store version first (plan README, \"STOP 3\"); nothing was built"
    require_tools gh
    sha="$(git -C "$ROOT" rev-parse -q --verify "refs/tags/$tag^{commit}")" || die "tag $tag does not exist locally"
    [ "$(version_at "$sha")" = "$version" ] || die "tauri.conf.json at $sha does not have version $version"
    git -C "$ROOT" cat-file -e "$sha:scripts/windows/msix/AppxManifest.xml.in" 2>/dev/null ||
      die "$tag does not contain the Store support (no scripts/windows/msix/AppxManifest.xml.in): Phases 12 and 13 of the Windows plan must be in it; nothing was built"
  fi
  [ -f "$min_file" ] || die "no minimum Windows build file at $min_file; nothing was built"
  [ -n "${MEMLORE_WIN_VM:-}" ] || die "MEMLORE_WIN_VM is not set: makeappx runs in the Windows VM; nothing was built"
  if [ "$dry_run" = 0 ]; then
    # The manifest template, its assets, the minimum build, the validator and vm.sh
    # come from this checkout: it must be the published main, with the tag on it.
    guard_tag
    head="$(git -C "$ROOT" rev-parse HEAD)"
    store_identity
  fi
  set_work_dir
  # Before the two long builds. `disk` only reads: the VM check, then its free space.
  bash "$ROOT/scripts/windows/vm.sh" disk || die "the Windows VM cannot be used now (see above); nothing was built"
  make_tmp
  lock_work_dir
  dir="$dir/store"
  rm -rf "$dir"
  mkdir -p "$dir"
  echo "$sha" >"$dir/COMMIT"

  step "Store: build $sha"
  build_installers

  step "Store: pack"
  if [ "$dry_run" = 0 ]; then
    check_clean_tree
    [ "$(git -C "$ROOT" rev-parse HEAD)" = "$head" ] || die "HEAD of $ROOT moved during the build: run --store again"
  fi
  MEMLORE_WIN_OUT="$dir/build" caffeinate -i bash "$ROOT/scripts/windows/vm.sh" msix \
    --arm64 "$dir/build/build-release-arm64/memlore.exe" --x64 "$dir/build/build-release-x64/memlore.exe" \
    --version "$version.0" --identity-name "${identity[0]}" --publisher "${identity[1]}" \
    --publisher-display-name "${identity[2]}" || die "packing the Store bundle failed (its output is above)"
  bundle="$dir/Memlore_$version.0.msixbundle"
  mv "$dir/build/msix/$(basename "$bundle")" "$bundle" || die "vm.sh left no $(basename "$bundle")"

  step "Store: validate"
  # The packages were made in the VM: they must hold what this Mac staged.
  python3 -I -B "$MSIX_DIR/validate-bundle.py" "$bundle" --identity-name "${identity[0]}" \
    --publisher "${identity[1]}" --version "$version.0" --min-build-file "$min_file" \
    --expect-stage "$dir/build/msix/stage" || valid=0
  if [ "$valid" = 0 ]; then
    mv "$bundle" "$bundle.refused" || die "the Store bundle is not valid and could not be renamed: do not use $bundle"
    rm -rf "$dir/build/msix" || true
    die "the Store bundle is not valid; it is kept as $bundle.refused"
  fi
  rm -rf "$dir/build/msix"
  if [ "$dry_run" = 0 ]; then
    # Partner Center's upload format: a zip that holds the bundle.
    ditto -c -k --norsrc --noextattr "$bundle" "${bundle%.msixbundle}.msixupload" || die "could not write the .msixupload"
    echo "upload to Partner Center: ${bundle%.msixbundle}.msixupload"
  fi
  echo "store bundle validated"
}

# ─── Main ─────────────────────────────────────────────────────────────────────

# Nothing that would bake a test endpoint or another config into a signed build.
guard_environment() {
  local secrets="${MEMLORE_RELEASE_SECRETS:-}" file name
  [ -z "${MEMLORE_UPDATE_ENDPOINT_TEST+x}" ] ||
    die "MEMLORE_UPDATE_ENDPOINT_TEST is set: never for a build that is signed or published; unset it"
  # The Tauri CLI's own variable for a merged --config.
  [ -z "${TAURI_CONFIG+x}" ] || die "TAURI_CONFIG is set: a release takes no extra config; unset it"
  # Cargo settings of the caller's shell. vm.sh sets the ones it needs itself.
  while IFS= read -r name; do
    case "$name" in
      RUSTFLAGS | CARGO_ENCODED_RUSTFLAGS | RUSTC_WRAPPER | RUSTC_WORKSPACE_WRAPPER | CARGO_TARGET_DIR | \
        CARGO_BUILD_* | CARGO_PROFILE_*) die "$name is set: it changes what is built, or where; unset it" ;;
    esac
  done < <(compgen -e)
  [ -n "$secrets" ] || return 0
  # The name as given and the file behind a symlink; the disk ignores case.
  for file in "$secrets" "$(realpath "$secrets" 2>/dev/null || true)"; do
    case "${file,,}" in
      .env | */.env | .env.* | */.env.* | *.env) die "MEMLORE_RELEASE_SECRETS points at a dotenv file: that holds the dev OAuth client" ;;
    esac
  done
}

# $1 without symlinks and "..". Unlike realpath(1), it may not exist yet.
real_path() { python3 -I -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$1"; }

parse_args() {
  [ $# -ge 1 ] || usage "no tag given"
  # The tag names the work dir that is wiped below: nothing runs before this.
  tag="$1"
  shift
  [[ "$tag" =~ ^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] ||
    die "the first argument must be a tag vX.Y.Z (got '$tag')"
  version="${tag#v}"
  while [ $# -gt 0 ]; do
    case "$1" in
      --dry-run) dry_run=1 ;;
      --resume) resume=1 ;;
      --store) store=1 ;;
      --ref)
        [ $# -ge 2 ] || usage "--ref needs a git ref"
        ref="$2"
        [[ -n "$ref" && "$ref" != -* ]] || die "bad git ref '$ref'"
        shift
        ;;
      -c | --config | --config=*) die "$1 is refused: a release is built with the committed config only" ;;
      *) usage "unknown argument '$1'" ;;
    esac
    shift
  done
  [ "$store" = 0 ] || [ "$resume" = 0 ] || die "--store is exclusive: it takes no --resume"
  [ -z "$ref" ] || [ "$dry_run" = 1 ] || die "--ref is for --dry-run only: a real run builds $tag"
  [ "$dry_run" = 0 ] || [ -n "$ref" ] || die "--dry-run needs --ref <ref>"
}

# The commit and the version of a dry run come from --ref.
resolve_dry_run_ref() {
  sha="$(git -C "$ROOT" rev-parse -q --verify "$ref^{commit}")" || die "unknown git ref '$ref'"
  version="$(version_at "$sha")" || exit 1
  [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "tauri.conf.json at $ref has version $version, not X.Y.Z"
  tag="v$version"
  echo "dry run of $ref: version $version, from its tauri.conf.json"
}

# Sets $dir, the work dir of $tag.
set_work_dir() {
  local home root="${MEMLORE_RELEASE_DIR:-/Volumes/Thi2TB/cargo-target/memlore-release}/windows"
  # Signing runs from the repository root, so a relative path would point elsewhere.
  [[ "$root" == /* ]] || die "MEMLORE_RELEASE_DIR must be an absolute path (now: '$root')"
  root="$(real_path "$root")" || die "could not resolve MEMLORE_RELEASE_DIR"
  home="$(real_path "$HOME")" || die "could not resolve the home folder"
  # The disk ignores case.
  [[ "${root,,}/" != "${home,,}/"* ]] || die "MEMLORE_RELEASE_DIR must not be in the home folder (now: '$root')"
  dir="$root/$tag"
  [ "$dry_run" = 0 ] || dir="$dir-dry-run"
}

main() {
  # vm.sh runs with the same `bash`.
  [ "${BASH_VERSINFO[0]}" -ge 5 ] || die "needs bash 5 or newer (this is $BASH_VERSION); run it with Homebrew's bash"
  # A key in the caller's environment would reach every child. From here on only
  # sign_files() has it, in its subshell, and passes it to the Tauri CLI alone.
  unset TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PATH TAURI_SIGNING_PRIVATE_KEY_PASSWORD
  # `gh -R owner/repo` means github.com, not another host.
  unset GH_HOST
  trap cleanup EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM

  parse_args "$@"
  if [ "$store" = 1 ]; then
    guard_environment
    run_store
    return 0
  fi

  # ─── Step 1: guards ─────────────────────────────────────────────────────────

  step "1/7 Guards"
  [ "$dry_run" = 1 ] || check_armed
  guard_environment
  require_tools git jq node pnpm python3 minisign shasum caffeinate realpath
  [ "$dry_run" = 1 ] || require_tools gh curl

  [ "$dry_run" = 0 ] || resolve_dry_run_ref
  set_work_dir
  make_tmp

  if [ "$dry_run" = 1 ]; then
    note_uncommitted
  else
    guard_tag
    [ "$(version_at "$sha")" = "$version" ] || die "tauri.conf.json at $sha does not have version $version"
    guard_release
    guard_feed_version
  fi
  load_pubkey "$sha"
  lock_work_dir

  if [ "$resume" = 1 ]; then
    resume_signed_set
  else
    [ "$dry_run" = 1 ] || guard_fresh_build
    install_tauri_cli
    # A missing key, a wrong password or a missing CLI stops here, not after the build.
    probe_signing
  fi
  echo "ok: $tag, commit $sha"

  if [ "$resume" = 0 ]; then
    step "2/7 Build"
    rm -rf "$dir"
    mkdir -p "$dir"
    echo "$sha" >"$dir/COMMIT"
    build_installers

    step "3/7 Collect"
    collect_release

    step "4/7 Sign"
    [ "$dry_run" = 1 ] || check_clean_tree
    sign_release
  fi

  step "5/7 Feed"
  make_feed

  if [ "$dry_run" = 1 ]; then
    rehearse_commit "$dir/windows-latest.json"
    echo ""
    echo "Dry run complete: $dir"
    echo "would upload 4 files, add the SmartScreen note, and commit and push $FEED_PATH"
    return 0
  fi

  step "6/7 Append to $tag"
  fail_note="macOS $tag is untouched and the Windows feed is unchanged: Windows users stay on their version.
Work dir: $dir
Once the cause is fixed: bash $SCRIPT_PATH $tag --resume"
  # On a --resume after the push, that note would be false.
  if feed_is_pushed; then note_feed_pushed; fi
  # Again, after the long build: the tag still is the commit that was built, on
  # origin too, and the macOS release is still there.
  guard_tag
  check_built_commit
  guard_release
  append_assets
  append_install_note
  check_macos_feed

  step "7/7 Publish the feed"
  publish_feed
  check_live_feed
  echo ""
  echo "Windows $tag is out: https://github.com/$REPO/releases/tag/$tag"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
