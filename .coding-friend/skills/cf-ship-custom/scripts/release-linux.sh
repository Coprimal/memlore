#!/usr/bin/env bash
# release-linux.sh — append the Linux bundles to a published desktop release,
# then publish the Linux update feed. Runs locally on this Mac only.
#
#   LINUX_RELEASES_ENABLED=1 bash …/release-linux.sh vX.Y.Z [--resume [--trust-release-assets]]
#   bash … release-linux.sh vX.Y.Z --dry-run [--resume]
#   bash … release-linux.sh vX.Y.Z --update-test [--app-version <x.y.z>]
#   bash … release-linux.sh --self-test
#
#   (no flag)      Real run, from `main`, after macOS vX.Y.Z is published. Refused
#                  unless LINUX_RELEASES_ENABLED=1 is set.
#   --dry-run      Steps 1-5 on the committed HEAD; uploads, commits and pushes
#                  nothing. Its 4 bundles ARE signed with the real updater key.
#   --update-test  Build A of the update test: arm64 only, its own version
#                  (default 0.0.1), never signed, implies --dry-run.
#   --resume       Never builds or signs: reuses the signed set of an earlier run of
#                  the same commit.
#   --trust-release-assets
#                  With --resume in a real run, when the work dir is gone: takes the
#                  complete set that is already on the release.
#   --self-test    Signs and verifies one dummy file in a temp dir.
#
# Steps, in order. Nothing leaves this Mac before step 6:
#   1. Guards    tag, version, published macOS release, clean `main`, and one
#                dummy file signed and verified before the long build.
#   2. Build     under one Linux lock, taken first: a detached worktree of the ref,
#                then both arches in the Linux build VMs, one at a time (linux.sh).
#   3. Collect   the bundles that match the SHA256SUMS of the in-VM guards.
#   4. Sign      on this Mac, in a subshell; every .sig verified by minisign.
#   5. Feed      written and validated by scripts/update-feed.ts.
#   6. Append    `gh release upload` of the 8 Linux files, never an overwrite.
#   7. Publish   commit and push website/updates/linux-latest.json, then wait
#                until https://memlore.app/updates/linux/latest.json serves it.
#
# A failure never touches macOS: upload_asset() is the only upload, and it
# refuses every name but the 8 Linux ones, so the macOS assets and latest.json
# cannot be written. A failure in steps 1-6 also leaves Linux users on their
# current feed: the feed moves only in step 7, after all 8 files were downloaded
# back and compared.
#
# Work dir (durable, one per build):
#   ${MEMLORE_RELEASE_DIR:-~/Library/Application Support/memlore-release}/linux/
#     vX.Y.Z/ | vX.Y.Z-dry-run/ | vX.Y.Z-update-test-<version>/
#       arm64/ x64/   bundles + SHA256SUMS, as linux.sh --out wrote them
#       release/      4 bundles, 4 .sig, RELEASE-SHA256SUMS
#       COMMIT        the commit it was built from
#       notes.md linux-latest.json linux-<arch>.log
#   .<that name>.lock/  held by the run that uses the work dir, until it ends
#
# The minisign key never enters a VM, an argument or the main shell. Setup and
# recovery: .github/release-setup.md, "Linux append".

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
SCRIPT_PATH="$SCRIPT_DIR/$(basename "${BASH_SOURCE[0]}")"
# The checkout that holds this script ("the shared checkout" below).
ROOT="$(cd "$SCRIPT_DIR/../../../.." && pwd -P)"

REPO="Coprimal/memlore"
FEED_PATH="website/updates/linux-latest.json"
FEED_URL="https://memlore.app/updates/linux/latest.json"
WT_ROOT="/Volumes/Thi2TB/vmpal-build/Memlore/release-wt"
# Lines linux.sh and bundle-guards.sh print. A signed build needs both, for each
# arch: the AppImage tools were pinned, and the --release guards ran.
PINNED_LINE="AppImage build tools verified (URL + SHA256)"
GUARD_LINE="guard: --release: openh264-sys2"

# What a run executes or trusts from the shared checkout (package.json decides
# how node reads update-feed.ts). The builds use the worktree's own copies.
TRUSTED_PATHS=(
  .coding-friend/skills/cf-ship-custom/scripts
  scripts/update-feed.ts
  scripts/linux/smoke-vm.sh
  scripts/linux/vmpal-common.sh
  src-tauri/tauri.conf.json
  package.json
)

# "<feed key> <arch dir> <kind>" of the 4 bundles.
BUNDLES=(
  "linux-aarch64-appimage arm64 AppImage"
  "linux-aarch64-deb arm64 deb"
  "linux-x86_64-appimage x64 AppImage"
  "linux-x86_64-deb x64 deb"
)

tag="" version="" app_version="" sha="" dir="" wt="" tmp="" pubkey=""
dry_run=0 update_test=0 resume=0 trust_release=0 lock_held=0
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
  sed -n '5,8s/^# *//p' "$SCRIPT_PATH" >&2
  exit 2
}

cleanup() {
  local rc=$?
  unlock_linux
  [ -z "$run_lock" ] || rm -rf "$run_lock"
  [ -z "$tmp" ] || rm -rf "$tmp"
  if [ "$rc" -ne 0 ]; then
    [ -z "$wt" ] || [ ! -e "$wt" ] || echo "The build worktree is kept: $wt" >&2
    [ -z "$fail_note" ] || printf '\n%s\n' "$fail_note" >&2
  fi
}

# ─── Names ────────────────────────────────────────────────────────────────────

# File name of bundle <arch dir> <kind> at version $3: the bundler's name, the
# release asset and assetName() in scripts/update-feed.ts are the same.
asset() {
  case "$1:$2" in
    arm64:AppImage) echo "Memlore_$3_aarch64.AppImage" ;;
    arm64:deb) echo "Memlore_$3_arm64.deb" ;;
    x64:AppImage) echo "Memlore_$3_amd64.AppImage" ;;
    x64:deb) echo "Memlore_$3_amd64.deb" ;;
    *) die "no asset name for $1 $2" ;;
  esac
}

# The 4 bundle names of this release, one per line.
bundle_names() {
  local entry arch kind
  for entry in "${BUNDLES[@]}"; do
    read -r _ arch kind <<<"$entry"
    asset "$arch" "$kind" "$version"
  done
}

# The 8 files this script may upload: the bundles and their .sig.
linux_assets() {
  local name
  while IFS= read -r name; do
    printf '%s\n%s.sig\n' "$name" "$name"
  done < <(bundle_names)
}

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
  [ $# -eq 0 ] || {
    built="$(pubkey_at "$1")" || exit 1
    [ "$built" = "$pubkey" ] || die "the updater public key at $1 is not the one at HEAD"
  }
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

# Signs and verifies a dummy file exactly as the bundles are.
probe_signing() {
  printf x >"$tmp/t.bin"
  sign_files "$tmp/t.bin" || die "signing the dummy file failed"
  verify_sig "$tmp/t.bin" || die "the dummy signature does not verify"
}

self_test() {
  require_tools git jq node minisign
  make_tmp
  load_pubkey
  probe_signing
  echo "self-test passed: signed and verified a dummy file"
}

# This run's scratch folder. The path is explicit: a bare `mktemp -d` ignores
# TMPDIR on macOS.
make_tmp() { tmp="$(mktemp -d "${TMPDIR:-/tmp}/memlore-release-linux.XXXXXX")"; }

require_tools() {
  local cmd
  for cmd in "$@"; do
    command -v "$cmd" >/dev/null 2>&1 || die "$cmd not found on PATH"
  done
}

# ─── Step 1: guards ───────────────────────────────────────────────────────────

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

# The feed is committed on `main`, never on a detached HEAD or inside a rebase.
check_on_main() {
  local branch name path
  branch="$(git -C "$ROOT" symbolic-ref --quiet --short HEAD || echo "a detached HEAD")"
  [ "$branch" = main ] || die "$ROOT is on $branch: a real run commits the feed on main (git checkout main)"
  for name in rebase-merge rebase-apply; do
    path="$(git -C "$ROOT" rev-parse --path-format=absolute --git-path "$name")" || die "git rev-parse failed in $ROOT"
    [ ! -e "$path" ] || die "a rebase is in progress in $ROOT: finish or abort it first"
  done
}

# No edit in the shared checkout to a file this run executes or trusts. Untracked
# files count too: `git diff` would not show them.
check_trusted_files() {
  local changed
  changed="$(git -C "$ROOT" status --porcelain -- "${TRUSTED_PATHS[@]}")" || die "git status failed in $ROOT"
  [ -z "$changed" ] || die "files this run executes or trusts have uncommitted changes in $ROOT:
$changed"
}

# The shared checkout can take the feed commit. Run before the long build, and
# again right before the first upload.
check_checkout() {
  check_origin
  check_on_main
  check_trusted_files
  git -C "$ROOT" fetch origin || die "git fetch origin failed"
  [ "$(git -C "$ROOT" rev-parse HEAD)" = "$(git -C "$ROOT" rev-parse origin/main)" ] ||
    push_failed "HEAD is not origin/main in $ROOT"
  git -C "$ROOT" diff --cached --quiet || die "something is staged in $ROOT: commit or unstage it first"
  local feeds
  feeds="$(git -C "$ROOT" status --porcelain -- website/updates/)" || die "git status failed in $ROOT"
  [ -z "$feeds" ] || die "website/updates/ has uncommitted changes (git status)"
}

guard_tag() {
  local remote
  sha="$(git -C "$ROOT" rev-parse -q --verify "refs/tags/$tag^{commit}")" || die "tag $tag does not exist locally"
  check_checkout
  remote="$(git -C "$ROOT" ls-remote --tags origin "refs/tags/$tag" | awk '{ print $1; exit }')" ||
    die "could not read the tags of origin"
  [ "$remote" = "$(git -C "$ROOT" rev-parse "refs/tags/$tag")" ] ||
    die "tag $tag on origin (${remote:-missing}) differs from the local tag"
  git -C "$ROOT" merge-base --is-ancestor "$sha" origin/main || die "$tag is not on origin/main"
}

guard_version() {
  local conf
  conf="$(git -C "$ROOT" show "$sha:src-tauri/tauri.conf.json" | jq -er .version)" ||
    die "could not read the version of $sha"
  [ "$conf" = "$version" ] || die "tauri.conf.json at $sha has version $conf, not $version"
}

# macOS first: vX is published (no draft, no prerelease) with its own assets.
guard_release() {
  local json name
  json="$(gh release view "$tag" -R "$REPO" --json isDraft,isPrerelease,assets)" ||
    die "no release $tag on $REPO: macOS publishes first"
  jq -e '.isDraft == false and .isPrerelease == false' <<<"$json" >/dev/null ||
    die "release $tag is a draft or a prerelease: macOS publishes first"
  for name in "Memlore_${version}_universal.dmg" latest.json; do
    jq -e --arg n "$name" 'any(.assets[]; .name == $n)' <<<"$json" >/dev/null ||
      die "release $tag has no $name: macOS publishes first"
  done
}

# The names of our 8 files that are already on the release, one per line.
assets_on_release() {
  local names name
  names="$(gh release view "$tag" -R "$REPO" --json assets --jq '.assets[].name')" ||
    die "could not list the assets of $tag"
  while IFS= read -r name; do
    if grep -qxF -- "$name" <<<"$names"; then printf '%s\n' "$name"; fi
  done < <(linux_assets)
}

# What --trust-release-assets is about to trust.
release_provenance() {
  gh release view "$tag" -R "$REPO" --json assets \
    --jq '.assets[] | select(.name | test("\\.(AppImage|deb)(\\.sig)?$")) | "  \(.name)  \(.size) bytes  \(.digest)  uploaded \(.createdAt)"'
}

# ─── The signed set (release/) ────────────────────────────────────────────────

write_manifest() {
  local names
  mapfile -t names < <(linux_assets)
  # Written last and moved in place: its presence means the set is complete.
  (cd "$1" && shasum -a 256 "${names[@]}" >.sums && mv .sums RELEASE-SHA256SUMS)
}

# Is $1 a complete, unchanged and correctly signed set of exactly our 8 files?
signed_set_ok() {
  local name
  [ -f "$1/RELEASE-SHA256SUMS" ] || return 1
  [ "$(awk '{ print $2 }' "$1/RELEASE-SHA256SUMS" | LC_ALL=C sort)" = "$(linux_assets | LC_ALL=C sort)" ] || return 1
  (cd "$1" && shasum -a 256 -c RELEASE-SHA256SUMS) || return 1
  while IFS= read -r name; do
    verify_sig "$1/$name" || return 1
  done < <(bundle_names)
}

# The set in $dir was built from the commit this run releases.
check_built_commit() {
  local built="no recorded commit"
  [ ! -f "$dir/COMMIT" ] || built="$(<"$dir/COMMIT")"
  [ "$built" = "$sha" ] ||
    die "the set in $dir was built from $built, not from $sha: it needs a rebuild. Delete that dir, then re-run without --resume"
}

# --resume: the signed set of an earlier run, else (real run, only with
# --trust-release-assets) the one on vX.
resume_signed_set() {
  local have count got name patterns=()
  if [ -e "$dir/release/RELEASE-SHA256SUMS" ]; then
    check_built_commit
    if signed_set_ok "$dir/release"; then
      echo "reusing the signed set in $dir; no build"
      return 0
    fi
  fi
  [ "$dry_run" = 0 ] || die "nothing to resume: no valid signed set in $dir/release"
  have="$(assets_on_release)" || exit 1
  [ -n "$have" ] || die "nothing to resume: no valid signed set in $dir/release and no Linux asset on $tag; re-run without --resume"
  count="$(wc -l <<<"$have")"
  [ "$count" -eq 8 ] ||
    die "partial upload and no local signed set; delete the Linux assets of $tag (gh release delete-asset $tag <name> -R $REPO --yes), then re-run without --resume. On $tag:
$have"
  echo "No valid signed set in $dir/release, but $tag has all 8 Linux files. Their signatures are checked, but nothing"
  echo "on this Mac proves which commit they were built from. On $tag:"
  release_provenance || die "could not list the assets of $tag"
  [ "$trust_release" = 1 ] ||
    die "to take these files as the build of $sha, re-run with --resume --trust-release-assets"
  mkdir -p "$dir"
  got="$(mktemp -d "$dir/.resume.XXXXXX")"
  while IFS= read -r name; do patterns+=(-p "$name"); done <<<"$have"
  gh release download "$tag" -R "$REPO" -D "$got" "${patterns[@]}" || die "downloading the Linux assets of $tag failed"
  while IFS= read -r name; do
    verify_sig "$got/$name" || die "a Linux asset of $tag is not signed by the updater key"
  done < <(bundle_names)
  write_manifest "$got" || die "could not write RELEASE-SHA256SUMS"
  rm -rf "$dir/release"
  mv "$got" "$dir/release"
  echo "$sha" >"$dir/COMMIT"
  echo "reusing the signed set of $tag, downloaded to $dir; no build"
}

# ─── Step 2: build ────────────────────────────────────────────────────────────

remove_worktree() {
  git -C "$ROOT" worktree remove --force "$wt" || die "could not remove the build worktree $wt"
}

# The build tree is still exactly $sha.
check_worktree() {
  local dirty
  dirty="$(git -C "$wt" status --porcelain)" || die "git status failed in $wt"
  [ -z "$dirty" ] || die "the build worktree changed ($1):
$dirty"
  [ "$(git -C "$wt" rev-parse HEAD)" = "$sha" ] || die "the build worktree is no longer at $sha ($1)"
}

# A detached worktree of the ref: uncommitted work in the shared checkout, or an
# edit made there during the build, can never reach a bundle.
make_worktree() {
  wt="$WT_ROOT/$sha"
  mkdir -p "$WT_ROOT" || die "cannot create $WT_ROOT (is Thi2TB mounted?)"
  if [ -e "$wt" ] || grep -qxF "worktree $wt" <<<"$(git -C "$ROOT" worktree list --porcelain)"; then
    echo "removing the worktree of an earlier run"
    remove_worktree
  fi
  git -C "$ROOT" worktree add --detach "$wt" "$sha" || die "git worktree add failed"
  (cd "$wt" && pnpm install --frozen-lockfile) || die "pnpm install failed in $wt"
  check_worktree "after pnpm install"
  echo "worktree: $wt"
  echo "commit:   $sha"
}

# One run per work dir, from here to its end: the Linux lock is released before
# signing. mkdir is atomic, so only one run can create the folder.
lock_work_dir() {
  local lock owner pid
  lock="$(dirname "$dir")/.$(basename "$dir").lock"
  mkdir -p "$(dirname "$dir")" || die "cannot create $(dirname "$dir")"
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

# Taken before the worktree or the work dir is touched: exit 75 changes nothing.
lock_linux() {
  local rc=0 vms="the arm64 build VM, then the amd64 build VM"
  [ "$update_test" = 0 ] || vms="the arm64 build VM"
  MEMLORE_VMPAL_SESSION="release-linux:$$" MEMLORE_LINUX_VM="$vms" \
    bash "$ROOT/scripts/linux/smoke-vm.sh" lock --purpose "release-linux $tag" || rc=$?
  if [ "$rc" = 75 ]; then
    echo "Another session holds the Linux lock: nothing was built or changed. Wait about 20 minutes, then run the same command again." >&2
    exit 75
  fi
  [ "$rc" = 0 ] || die "could not take the Linux lock"
  lock_held=1
}

unlock_linux() {
  [ "$lock_held" = 1 ] || return 0
  lock_held=0
  MEMLORE_VMPAL_SESSION="release-linux:$$" bash "$ROOT/scripts/linux/smoke-vm.sh" unlock ||
    echo "warning: could not release the Linux lock ~/.vmpal-locks/linux.lock (session release-linux:$$)" >&2
}

# Runs "$@" (one linux.sh call) with the release build secrets. The only place
# that loads them; a subshell like sign_files, so gh, git and the signing step
# never inherit them.
with_build_secrets() (
  { set +x; } 2>/dev/null
  # docs/ is untracked, so the secrets are in the main checkout, never in $wt.
  common="$(git -C "$ROOT" rev-parse --path-format=absolute --git-common-dir)" || exit 1
  REPO_ROOT="${common%/.git}"
  # shellcheck source=_release-materials.sh
  source "$SCRIPT_DIR/_release-materials.sh" || exit 1
  load_release_secrets GDRIVE_CLIENT_ID GDRIVE_CLIENT_SECRET GOOGLE_FONTS_API_KEY MEMLORE_MAPKIT_TOKEN || exit 1
  export MEMLORE_VMPAL_SESSION="release-linux:$$"
  "$@"
)

# One arch at a time; each linux.sh call stops its build VM before it returns.
build_bundles() {
  local failed="build failed; logs: $dir/linux-*.log"
  if [ "$update_test" = 1 ]; then
    with_build_secrets caffeinate -i bash "$wt/scripts/linux/linux.sh" aarch64 bundle --mode update-test \
      --app-version "$app_version" --out "$dir/arm64" 2>&1 | tee "$dir/linux-arm64.log" || die "the arm64 $failed"
    check_worktree "after the arm64 bundle"
    return 0
  fi
  echo "arm64 first, then x64. x64 compiles under Rosetta, about 5 times slower: expect hours."
  with_build_secrets caffeinate -i bash "$wt/scripts/linux/linux.sh" aarch64 bundle --mode rc --out "$dir/arm64" 2>&1 |
    tee "$dir/linux-arm64.log" || die "the arm64 $failed"
  check_worktree "after the arm64 bundle"
  check_build_log "$dir/linux-arm64.log" aarch64
  # Hours have passed: the x64 build loads the same files of the shared checkout.
  check_trusted_files
  with_build_secrets caffeinate -i bash "$wt/scripts/linux/linux.sh" x86_64 bundle --mode rc --out "$dir/x64" 2>&1 |
    tee "$dir/linux-x64.log" || die "the x64 $failed"
  check_worktree "after the x64 bundle"
  check_build_log "$dir/linux-x64.log" x86_64
}

# A bundle that will be signed: its tools were pinned and its guards ran.
check_build_log() {
  local line
  # The whole line, once: linux.sh prints it after its last check of the tools.
  [ "$(grep -cxF -- "==> $PINNED_LINE" "$1")" = 1 ] ||
    die "the $2 build did not print the line \"==> $PINNED_LINE\" exactly once; log: $1"
  for line in "$GUARD_LINE" "LINUX OK bundle $2"; do
    grep -qF -- "$line" "$1" || die "the $2 build did not print \"$line\"; log: $1"
  done
}

# Refuses before the lock and the long build when linux.sh cannot make a bundle
# that may be signed (Linux plan 8.1, precondition).
guard_build_tools() {
  local need script
  script="$(git -C "$ROOT" show "$sha:scripts/linux/linux.sh")" || die "no scripts/linux/linux.sh at $sha"
  for need in "$PINNED_LINE" "--release"; do
    grep -qF -- "$need" <<<"$script" ||
      die "scripts/linux/linux.sh at $sha has no \"$need\": it must pin the AppImage build tools and pass --release to bundle-guards.sh before a bundle is signed (docs/LATER.md, \"Linux plan — Phase 8 notes\")"
  done
}

# ─── Step 3: collect ──────────────────────────────────────────────────────────

# $dir/<arch> holds exactly the AppImage and .deb of version $2, under their
# expected names, with the hashes written right after the in-VM guards.
check_collected() {
  local d="$dir/$1" listed expected
  [ -f "$d/SHA256SUMS" ] || die "no $d/SHA256SUMS"
  listed="$(sed -E 's/^[0-9a-f]{64}  //' "$d/SHA256SUMS" | LC_ALL=C sort)"
  expected="$({ asset "$1" AppImage "$2" && asset "$1" deb "$2"; } | LC_ALL=C sort)"
  [ "$listed" = "$expected" ] || die "$d/SHA256SUMS lists:
$listed
expected:
$expected"
  (cd "$d" && shasum -a 256 -c SHA256SUMS) || die "a bundle in $d is not the one the guards checked"
}

collect_release() {
  local entry arch kind
  for entry in "${BUNDLES[@]}"; do
    read -r _ arch kind <<<"$entry"
    cp "$dir/$arch/$(asset "$arch" "$kind" "$version")" "$dir/release/"
  done
  check_release_bundles
}

# The bundles in release/ are the bytes that passed the in-VM guards. Run after
# the copy, and again after signing.
check_release_bundles() {
  (cd "$dir/release" && cat ../arm64/SHA256SUMS ../x64/SHA256SUMS | shasum -a 256 -c -) ||
    die "a bundle in $dir/release differs from the guarded one"
}

# ─── Step 5: feed ─────────────────────────────────────────────────────────────

update_feed() { node --experimental-strip-types "$ROOT/scripts/update-feed.ts" "$@"; }

# Every signature in the feed is the .sig that goes on the release, and every
# url names a file of the signed set.
feed_matches_release() {
  local entry key arch kind name signature url
  for entry in "${BUNDLES[@]}"; do
    read -r key arch kind <<<"$entry"
    name="$(asset "$arch" "$kind" "$version")"
    signature="$(jq -er --arg k "$key" '.platforms[$k].signature' "$1")" || return 1
    url="$(jq -er --arg k "$key" '.platforms[$k].url' "$1")" || return 1
    if [ "$signature" != "$(<"$dir/release/$name.sig")" ] || [ "${url##*/}" != "$name" ] ||
      [ -z "$(expected_sha "$name")" ]; then
      echo "error: $key in $1 does not match $dir/release/$name" >&2
      return 1
    fi
  done
}

make_feed() {
  local feed="$dir/linux-latest.json" previous=()
  if [ "$resume" = 1 ] && [ -f "$feed" ] && update_feed validate --os linux "$feed" && feed_matches_release "$feed"; then
    echo "reusing $feed"
    return 0
  fi
  if [ "$dry_run" = 1 ]; then
    echo "dry run" >"$dir/notes.md"
  else
    gh release view "$tag" -R "$REPO" --json body -q .body >"$dir/notes.md" || die "could not read the notes of $tag"
    # Never in a dry run: a committed feed of the same version has other notes.
    [ ! -f "$ROOT/$FEED_PATH" ] || previous=(--previous "$ROOT/$FEED_PATH")
  fi
  update_feed generate --os linux --tag "$tag" --assets "$dir/release" "${previous[@]}" \
    --notes "$dir/notes.md" --out "$feed" || die "could not generate the feed"
  update_feed validate --os linux "$feed" || die "the generated feed is not valid"
  feed_matches_release "$feed" || die "the feed does not match the signed set"
}

# A resumed feed skipped `generate`, so its downgrade checks are repeated here.
guard_committed_feed() {
  local current newest
  [ -f "$ROOT/$FEED_PATH" ] || return 0
  current="$(jq -er .version "$ROOT/$FEED_PATH")" || die "$FEED_PATH has no version"
  newest="$(printf '%s\n' "$current" "$version" | sort -V | tail -n 1)"
  [ "$newest" = "$version" ] || die "the Linux feed is already at $current: $tag would be a downgrade"
  [ "$current" != "$version" ] || cmp -s "$dir/linux-latest.json" "$ROOT/$FEED_PATH" ||
    die "a different feed for $version is already committed ($FEED_PATH)"
}

# ─── Step 6: append (writes to the GitHub release) ────────────────────────────

expected_sha() { awk -v n="$1" '$2 == n { print $1 }' "$dir/release/RELEASE-SHA256SUMS"; }

# The only `gh release upload`. Refuses any name but our 8, so it can never
# write latest.json or a macOS asset. No --clobber: gh refuses an existing name.
upload_asset() {
  local cut="If the upload was cut short, delete that one asset (gh release delete-asset $tag $1 -R $REPO --yes), then re-run with --resume"
  grep -qxF -- "$1" <<<"$(linux_assets)" || die "refusing to upload $1: not a Linux asset of $tag"
  gh release upload "$tag" "$dir/release/$1" -R "$REPO" || die "uploading $1 failed. $cut"
}

# Downloads $1 from the release and compares it with the signed set.
check_uploaded() {
  local got cut="If its upload was cut short, delete that one asset (gh release delete-asset $tag $1 -R $REPO --yes), then re-run with --resume"
  gh release download "$tag" -R "$REPO" -p "$1" -D "$tmp/back" || die "downloading $1 from $tag failed. $cut"
  got="$(shasum -a 256 "$tmp/back/$1" | awk '{ print $1 }')"
  rm -f "$tmp/back/$1"
  [ "$got" = "$(expected_sha "$1")" ] ||
    die "$1 on $tag has SHA256 $got, not the signed set's. It is never overwritten. $cut"
  echo "ok: $1 on $tag matches"
}

# Everything on the release that is not ours, to prove it did not change.
other_assets() {
  gh release view "$tag" -R "$REPO" --json assets \
    --jq '.assets[] | select(.name | test("\\.(AppImage|deb)(\\.sig)?$") | not) | "\(.name) \(.id) \(.size) \(.digest)"' |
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
  done < <(linux_assets)
  after="$(other_assets)" || die "could not list the assets of $tag"
  [ "$before" = "$after" ] || die "an asset of $tag that is not a Linux one changed during the append (not by this script); before:
$before
after:
$after"
  echo "ok: 8 Linux files on $tag; the macOS assets and latest.json are unchanged"
}

# ─── Step 7: publish the feed (writes to origin/main) ─────────────────────────

# Commit $1 is the only one that origin/main lacks, sits on top of it, touches
# only the feed, and holds exactly the validated feed of this work dir.
feed_commit_ok() {
  git -C "$ROOT" merge-base --is-ancestor origin/main "$1" &&
    [ "$(git -C "$ROOT" rev-list origin/main..HEAD)" = "$1" ] &&
    [ "$(git -C "$ROOT" diff --no-renames --name-only origin/main "$1")" = "$FEED_PATH" ] &&
    [ -f "$dir/linux-latest.json" ] &&
    git -C "$ROOT" show "$1:$FEED_PATH" >"$tmp/committed-feed.json" &&
    cmp -s "$tmp/committed-feed.json" "$dir/linux-latest.json"
}

# Stops with $1. Only a commit that passes the checks above gets a push command,
# and that command names the commit: a plain push would publish whatever else is
# on main.
push_failed() {
  local head
  head="$(git -C "$ROOT" rev-parse HEAD)" || die "$1"
  if feed_commit_ok "$head"; then
    die "$1. The Linux feed commit is local only. In $ROOT run:
  git push origin $head:refs/heads/main
then re-run with --resume"
  fi
  echo "Commits in $ROOT that are not on origin/main:" >&2
  git -C "$ROOT" log origin/main..HEAD --oneline >&2 || true
  die "$1. main and origin/main differ by more than one valid feed commit (none listed: main is only behind). Nothing was pushed; resolve it by hand, then re-run with --resume"
}

note_feed_pushed() {
  fail_note="The Linux files are on $tag and the feed commit is pushed, but the live feed is not confirmed.
Once the website deploy is fine: LINUX_RELEASES_ENABLED=1 bash $SCRIPT_PATH $tag --resume"
}

# Commits exactly the feed and pushes exactly that commit.
publish_feed() {
  local t0 feed_sha ahead
  check_on_main
  if cmp -s "$dir/linux-latest.json" "$ROOT/$FEED_PATH"; then
    echo "$FEED_PATH is already committed"
    note_feed_pushed
    return 0
  fi
  ahead="$(git -C "$ROOT" rev-list origin/main..HEAD)" || die "git rev-list failed in $ROOT"
  [ -z "$ahead" ] || push_failed "main got a commit during the append; the feed is not committed"
  mkdir -p "$ROOT/${FEED_PATH%/*}"
  cp "$dir/linux-latest.json" "$ROOT/$FEED_PATH"
  if ! git -C "$ROOT" add -- "$FEED_PATH" ||
    ! git -C "$ROOT" commit -m "chore(release): linux feed $tag" -- "$FEED_PATH"; then
    die "committing the feed failed; undo the change of $FEED_PATH in $ROOT, then re-run with --resume"
  fi

  git -C "$ROOT" fetch origin || push_failed "git fetch failed"
  if ! git -C "$ROOT" merge-base --is-ancestor origin/main HEAD; then
    git -C "$ROOT" pull --rebase --autostash origin main || {
      git -C "$ROOT" rebase --abort 2>/dev/null || true
      push_failed "git pull --rebase failed"
    }
  fi
  feed_sha="$(git -C "$ROOT" rev-parse HEAD)"
  # Another session may commit in this checkout at any time.
  feed_commit_ok "$feed_sha" ||
    push_failed "the commit to push is not exactly the validated feed (another commit on main, or a changed feed file)"
  # 30 s early: the clocks of this Mac and GitHub may differ.
  t0="$(date -u -v-30S +%Y-%m-%dT%H:%M:%SZ)"
  if ! git -C "$ROOT" push origin "$feed_sha:refs/heads/main"; then
    git -C "$ROOT" fetch origin || true
    push_failed "git push failed"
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
    if curl -fsSL --max-time 20 -o "$tmp/live.json" "$FEED_URL" && cmp -s "$tmp/live.json" "$ROOT/$FEED_PATH"; then
      echo "ok: $FEED_URL serves $version"
      return 0
    fi
    sleep 15
  done
  die "$FEED_URL does not serve the committed feed after 15 minutes"
}

# ─── Main ─────────────────────────────────────────────────────────────────────

main() {
  # linux.sh needs it too, and runs with the same `bash`.
  [ "${BASH_VERSINFO[0]}" -ge 5 ] || die "needs bash 5 or newer (this is $BASH_VERSION); run it with Homebrew's bash"
  [ $# -ge 1 ] || usage
  # A key in the caller's environment would reach every child. From here on only
  # sign_files() has it, in its subshell, and passes it to the Tauri CLI alone.
  unset TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PATH TAURI_SIGNING_PRIVATE_KEY_PASSWORD
  trap cleanup EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM

  if [ "$1" = --self-test ]; then
    [ $# -eq 1 ] || usage
    self_test
    return 0
  fi

  # The tag names the work dir that is wiped below: nothing runs before this.
  tag="$1"
  shift
  [[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "the first argument must be a tag vX.Y.Z (got '$tag')"
  version="${tag#v}"
  while [ $# -gt 0 ]; do
    case "$1" in
      --dry-run) dry_run=1 ;;
      --update-test) update_test=1 ;;
      --resume) resume=1 ;;
      --trust-release-assets) trust_release=1 ;;
      --app-version)
        [ $# -ge 2 ] || usage
        app_version="$2"
        [[ "$app_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "--app-version must be X.Y.Z (got '$app_version')"
        shift
        ;;
      *) usage ;;
    esac
    shift
  done
  [ -z "$app_version" ] || [ "$update_test" = 1 ] || die "--app-version is for --update-test only"
  [ "$update_test" = 0 ] || [ "$resume" = 0 ] || die "--update-test has no --resume: run it again"
  [ "$trust_release" = 0 ] || { [ "$resume" = 1 ] && [ "$dry_run" = 0 ]; } ||
    die "--trust-release-assets is for a real run with --resume only"

  local root="${MEMLORE_RELEASE_DIR:-$HOME/Library/Application Support/memlore-release}/linux"
  # Signing runs from the repository root, so a relative path would point elsewhere.
  case "$root" in /*) ;; *) die "MEMLORE_RELEASE_DIR must be an absolute path (now: '$root')" ;; esac
  if [ "$update_test" = 1 ]; then
    dry_run=1
    app_version="${app_version:-0.0.1}"
    dir="$root/$tag-update-test-$app_version"
  elif [ "$dry_run" = 1 ]; then
    dir="$root/$tag-dry-run"
  else
    dir="$root/$tag"
  fi

  # ─── Step 1: guards ─────────────────────────────────────────────────────────

  step "1/7 Guards"
  if [ "$dry_run" = 0 ]; then
    [ "${LINUX_RELEASES_ENABLED:-}" = 1 ] ||
      die "a real run publishes: it needs LINUX_RELEASES_ENABLED=1 (now: '${LINUX_RELEASES_ENABLED:-unset}'). The cf-ship skill, Step B7b, holds the value"
    [ -z "${MEMLORE_RELEASE_STOP_AFTER_WORKTREE+x}${MEMLORE_RELEASE_WT_ROOT+x}" ] ||
      die "MEMLORE_RELEASE_STOP_AFTER_WORKTREE and MEMLORE_RELEASE_WT_ROOT are for --dry-run only; unset them"
  fi
  WT_ROOT="${MEMLORE_RELEASE_WT_ROOT:-$WT_ROOT}"
  [ -z "${MEMLORE_UPDATE_ENDPOINT_TEST+x}" ] ||
    die "MEMLORE_UPDATE_ENDPOINT_TEST is set: never for a build that is signed or published; unset it"
  require_tools git gh jq node pnpm minisign shasum curl caffeinate realpath
  local secrets="${MEMLORE_RELEASE_SECRETS:-}" file
  if [ -n "$secrets" ]; then
    # The name as given and the file behind a symlink; the disk ignores case.
    for file in "$secrets" "$(realpath "$secrets" 2>/dev/null || true)"; do
      case "${file,,}" in
        .env | */.env | .env.* | */.env.* | *.env) die "MEMLORE_RELEASE_SECRETS points at a dotenv file: that holds the dev OAuth client" ;;
      esac
    done
  fi
  make_tmp

  if [ "$dry_run" = 1 ]; then
    check_trusted_files
    sha="$(git -C "$ROOT" rev-parse HEAD)" || die "git rev-parse HEAD failed"
  else
    guard_tag
  fi
  guard_version
  [ "$dry_run" = 1 ] || guard_release
  load_pubkey "$sha"
  lock_work_dir

  if [ "$resume" = 1 ]; then
    resume_signed_set
  elif [ "$dry_run" = 0 ]; then
    if [ -e "$dir/release/RELEASE-SHA256SUMS" ]; then
      check_built_commit
      die "$tag already collected in $dir; re-run with --resume, or delete the dir to rebuild"
    fi
    # Before the long build: a rebuild is never byte-identical, so it could only
    # fail against assets that are already public.
    local present
    present="$(assets_on_release)" || exit 1
    [ -z "$present" ] || die "$tag already has Linux assets; re-run with --resume"
  fi
  # A missing key, a wrong password or a missing CLI stops here, not in hours.
  if [ "$resume" = 0 ] && [ "$update_test" = 0 ] && [ "${MEMLORE_RELEASE_STOP_AFTER_WORKTREE:-}" != 1 ]; then
    guard_build_tools
    probe_signing
  fi
  echo "ok: $tag, commit $sha"

  if [ "$resume" = 0 ]; then
    # ─── Step 2: build ────────────────────────────────────────────────────────

    step "2/7 Build"
    lock_linux
    make_worktree
    if [ "${MEMLORE_RELEASE_STOP_AFTER_WORKTREE:-}" = 1 ]; then
      remove_worktree
      echo "stopped after the worktree (MEMLORE_RELEASE_STOP_AFTER_WORKTREE=1)"
      return 0
    fi
    if [ "$dry_run" = 1 ]; then
      rm -rf "$dir"
    else
      rm -rf "$dir/arm64" "$dir/x64" "$dir/release" "$dir/COMMIT"
    fi
    mkdir -p "$dir"
    echo "$sha" >"$dir/COMMIT"
    build_bundles

    # ─── Step 3: collect ──────────────────────────────────────────────────────

    step "3/7 Collect"
    if [ "$update_test" = 1 ]; then
      check_collected arm64 "$app_version"
      remove_worktree
      unlock_linux
      echo "Build A ($app_version, arm64, unsigned): $dir/arm64"
      return 0
    fi
    check_collected arm64 "$version"
    check_collected x64 "$version"
    # The worktree path depends only on the commit, so it goes before the lock.
    remove_worktree
    unlock_linux
    mkdir "$dir/release"
    collect_release

    # ─── Step 4: sign ─────────────────────────────────────────────────────────

    step "4/7 Sign"
    local names name
    mapfile -t names < <(bundle_names)
    check_trusted_files
    sign_files "${names[@]/#/$dir/release/}" || die "signing failed"
    check_release_bundles
    for name in "${names[@]}"; do
      verify_sig "$dir/release/$name" || die "a new signature does not verify"
    done
    write_manifest "$dir/release" || die "could not write RELEASE-SHA256SUMS"
  fi

  # ─── Step 5: feed ───────────────────────────────────────────────────────────

  step "5/7 Feed"
  make_feed

  if [ "$dry_run" = 1 ]; then
    echo ""
    echo "Dry run complete: $dir"
    echo "would upload 8 files, would commit $FEED_PATH"
    return 0
  fi

  # ─── Step 6: append ─────────────────────────────────────────────────────────

  step "6/7 Append to $tag"
  fail_note="macOS $tag is untouched and the Linux feed is unchanged: Linux users stay on their version.
Work dir: $dir
Once the cause is fixed: LINUX_RELEASES_ENABLED=1 bash $SCRIPT_PATH $tag --resume"
  check_checkout
  guard_committed_feed
  append_assets

  # ─── Step 7: publish the feed ───────────────────────────────────────────────

  step "7/7 Publish the feed"
  publish_feed
  check_live_feed
  echo ""
  echo "Linux $tag is out: https://github.com/$REPO/releases/tag/$tag"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
