#!/usr/bin/env bash
#
# publish-cask.sh - Write the Memlore Homebrew cask to the Coprimal tap.
#
# Users install with `brew install --cask coprimal/tap/memlore`. The tap is the GitHub repo
# Coprimal/homebrew-tap, shared by every Coprimal app (one Casks/<token>.rb each); this script
# owns Casks/memlore.rb only. It renders the whole cask from the heredoc below, with the sha256
# that GitHub reports for the release's Memlore_${VERSION}_universal.dmg asset (so it always matches what
# brew downloads, and no local file is needed), then commits it to the tap through the GitHub
# contents API ("memlore X.Y.Z"). Nothing is cloned and nothing in this repo changes.
#
# Re-runnable: when the tap already holds the same cask it does nothing. .coding-friend/skills/cf-ship-custom/scripts/release-mac-local.sh runs it as its last step;
# if that step fails, the release is already out, so fix the cause and re-run only this script
# with the version.
#
# Prereqs:
#   - gh CLI authenticated, with push rights on <TAP_REPO> (default <GH_REPO owner>/homebrew-tap)
#   - the GitHub Release vX.Y.Z of <GH_REPO> (default Coprimal/memlore) holds Memlore_${VERSION}_universal.dmg
#
# Usage:
#   scripts/publish-cask.sh                  # version = version in HEAD:src-tauri/tauri.conf.json
#   scripts/publish-cask.sh 1.2.3
#   scripts/publish-cask.sh --print [1.2.3]  # print the cask only, write nothing
#   GH_REPO=owner/repo TAP_REPO=owner/homebrew-tap scripts/publish-cask.sh
#
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
GH_REPO="${GH_REPO:-Coprimal/memlore}"
# The tap of the release repo's owner: a fork release (GH_REPO=me/memlore) never writes to Coprimal's tap.
TAP_REPO="${TAP_REPO:-${GH_REPO%%/*}/homebrew-tap}"
CASK_PATH="Casks/memlore.rb"

PRINT=false
VERSION=""
for arg in "$@"; do
  case "$arg" in
    --print) PRINT=true ;;
    -*) echo "usage: scripts/publish-cask.sh [--print] [X.Y.Z]" >&2; exit 1 ;;
    *) VERSION="$arg" ;;
  esac
done

cd "$REPO_ROOT"
command -v gh >/dev/null || { echo "error: gh CLI not installed (https://cli.github.com)" >&2; exit 1; }

if [[ -z "$VERSION" ]]; then
  VERSION="$(git show HEAD:src-tauri/tauri.conf.json \
    | sed -nE 's/^[[:space:]]*"version"[[:space:]]*:[[:space:]]*"([0-9]+\.[0-9]+\.[0-9]+)".*/\1/p' \
    | head -1)"
fi
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] \
  || { echo "error: version must be X.Y.Z (got '${VERSION:-}')" >&2; exit 1; }

# sha256 of the asset, as GitHub computed it on upload ("sha256:<hex>").
ASSET_NAME="Memlore_${VERSION}_universal.dmg"
DIGEST="$(gh api "repos/$GH_REPO/releases/tags/v$VERSION" \
  --jq ".assets[] | select(.name == \"$ASSET_NAME\") | .digest")" \
  || { echo "error: no GitHub Release v$VERSION in $GH_REPO" >&2; exit 1; }
SHA256="${DIGEST#sha256:}"
[[ "$SHA256" =~ ^[0-9a-f]{64}$ ]] \
  || { echo "error: release v$VERSION has no $ASSET_NAME asset with a sha256 digest (got '${DIGEST:-}')" >&2; exit 1; }

# Tauri app, universal DMG, macOS 13+ (tauri.conf.json); it updates itself with the Tauri
# updater. Its autostart login item is a LaunchAgent labelled Memlore, hence uninstall launchctl +
# quit. web-v* releases share the repo but are never Latest, so livecheck github_latest is the app.
# auto_updates: the app updates itself. zap lists only what the release app writes.
CASK="$(cat <<EOF
cask "memlore" do
  version "$VERSION"
  sha256 "$SHA256"

  url "https://github.com/$GH_REPO/releases/download/v#{version}/Memlore_#{version}_universal.dmg"
  name "Memlore"
  desc "Privacy-first, local-first journal with optional AI"
  homepage "https://memlore.app/"

  livecheck do
    url :url
    strategy :github_latest
  end

  auto_updates true
  depends_on macos: :ventura

  app "Memlore.app"

  uninstall launchctl: "Memlore",
            quit:      "app.memlore"

  zap trash: [
    "~/Library/Application Support/app.memlore",
    "~/Library/Caches/app.memlore",
    "~/Library/LaunchAgents/Memlore.plist",
    "~/Library/Logs/app.memlore",
    "~/Library/WebKit/app.memlore",
  ]
end
EOF
)"

if $PRINT; then
  printf '%s\n' "$CASK"
  exit 0
fi

# Current file in the tap: its blob sha (needed to update it) and content, or none yet.
CUR_SHA=""
CUR_CONTENT=""
if CUR_SHA="$(gh api "repos/$TAP_REPO/contents/$CASK_PATH" --jq '.sha' 2>/dev/null)"; then
  CUR_CONTENT="$(gh api "repos/$TAP_REPO/contents/$CASK_PATH" --jq '.content' | base64 -D)"
else
  CUR_SHA=""
  gh api "repos/$TAP_REPO" >/dev/null 2>&1 \
    || { echo "error: tap repo $TAP_REPO not found (or gh has no access)" >&2; exit 1; }
fi

if [[ "$CUR_CONTENT" == "$CASK" ]]; then
  echo "Cask already up to date: $TAP_REPO/$CASK_PATH is memlore $VERSION."
  exit 0
fi

echo "==> Writing $TAP_REPO/$CASK_PATH (memlore $VERSION)"
args=(-X PUT "repos/$TAP_REPO/contents/$CASK_PATH"
  -f "message=memlore $VERSION"
  -f "content=$(printf '%s\n' "$CASK" | base64 | tr -d '\n')")
[[ -n "$CUR_SHA" ]] && args+=(-f "sha=$CUR_SHA")
gh api "${args[@]}" --jq '.commit.html_url'

echo
echo "Done. brew install --cask coprimal/tap/memlore now installs $VERSION."
echo "  Check: brew update && brew info --cask coprimal/tap/memlore"
