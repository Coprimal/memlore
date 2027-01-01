# Release setup

Everything needed to publish a signed, notarized macOS build: the local
materials the release path reads on this Mac, and the GitHub secrets
`.github/workflows/release.yml` still holds (`/cf-ship` no longer dispatches it:
`--cloud` was removed on 2026-12-05). Maintainer reference — you only do this
once.

> This lives in `.github/` rather than `docs/` on purpose: `docs/` is gitignored
> in this repository, so anything written there never reaches a clone.

## How a release happens

1. `/cf-ship` decides the version bump from the commits, updates `CHANGELOG.md`
   and the website changelog, bumps the four version files, and pushes a stable
   `v<version>` tag. Pushing a tag starts nothing: both workflows are
   `workflow_dispatch`-only.
2. `/cf-ship` then runs
   `.coding-friend/skills/cf-ship-custom/scripts/release-mac-local.sh <tag>` on
   this Mac (see [Local release (default)](#local-release-default)). It never
   dispatches a GitHub Actions workflow.
3. The script signs with Developer ID, notarizes through App Store Connect,
   builds a universal binary, and uploads `.dmg`, `.app.tar.gz`,
   `.app.tar.gz.sig` and `latest.json` to a GitHub Release.
4. Installed apps read `latest.json` and offer the update.

Only stable `vX.Y.Z` tags are released; prereleases (`-beta`, `-rc`) are
discontinued and a tag containing `-` is refused. The historical
`v0.1.0-rc.1` prerelease stays published. The app has one update channel and
reads `/releases/latest/download/latest.json`. Builds up to v0.2.5 still offer
a beta setting, which resolves the newest release through the API instead.

The web companion ships the same way under its own stable `web-v<version>`
tags: `deploy-web-local.sh <tag>` from the tag commit. After the deploy, it
publishes a GitHub Release for the web tag (notes from its
`CHANGELOG.md` section), always with `--latest=false` so `/releases/latest`
stays on the desktop release. It is skipped while the latest desktop release is
older than v0.2.6: builds up to v0.2.5 take the single newest release on their
beta setting and reject a `web-v*` tag; v0.2.6 has no beta setting. The floor
does not help a user still running v0.2.5 or older with beta selected: they see
an update only while a `v*` release is the newest one, until they update once
or switch to stable. Accepted on purpose.

`release.yml` and `deploy-web.yml` stay in the repository but `/cf-ship` never
dispatches them. If one is ever dispatched by hand: before any secret is read,
`release.yml` refuses a tag that already has a release, and both workflows
refuse a tag whose commit is not on `main`; a dispatch runs the workflow file
**as it was at the tag's commit**, so never dispatch one on a pre-guard tag
(`v0.2.3`, `web-v0.2.1` and older).

## OS-append (Linux, Windows)

One `v*` release carries every desktop OS. macOS goes first and the other OSes
are appended to it:

- macOS publishes `vX` first, unchanged (`release-mac-local.sh`). Its
  `latest.json` keeps exactly the `darwin-*` keys and is never rewritten:
  installed macOS builds read `/releases/latest/download/latest.json`.
- Each other OS then uploads its bundles into the same published `vX` with
  `gh release upload` (never `--clobber` on a live asset, no tauri-action, no
  per-OS tags).
- Only once its assets are on the release does it commit and push to `main`
  `website/updates/<os>-latest.json`, written and validated by
  `scripts/update-feed.ts`. The website build serves it at
  `https://memlore.app/updates/<os>/latest.json`, which that OS's installed
  builds read. A failed append leaves that OS on its previous feed and never
  touches macOS.
- Every OS append runs locally on this Mac: Linux through `release-linux.sh`
  (see "Linux append" below), which builds in the Linux build VMs through
  `scripts/linux/linux.sh`; Windows per the Windows plan. An OS append never has
  a GitHub Actions variant, and `/cf-ship` has no `--cloud` (removed on
  2026-12-05).
- The minisign key never leaves the Mac: build machines and VMs build
  unsigned, the Mac signs.
- Windows: `release-windows-local.sh`, see [Windows append](#windows-append).
- `MEMLORE_UPDATE_ENDPOINT_TEST` is never set for a build that a release script
  signs or publishes.

### Linux append

`release-linux.sh` (in `.coding-friend/skills/cf-ship-custom/scripts/`) runs on
this Mac, from `main`, after macOS `vX` is published. There is no GitHub Actions
path and no cloud variant.

```bash
S=.coding-friend/skills/cf-ship-custom/scripts/release-linux.sh
bash $S --self-test        # signs and verifies one dummy file
bash $S vX.Y.Z --dry-run   # builds and signs the committed HEAD, publishes nothing

LINUX_RELEASES_ENABLED=1 bash $S vX.Y.Z            # the real run
LINUX_RELEASES_ENABLED=1 bash $S vX.Y.Z --resume   # continues a run whose bundles are already signed
```

`LINUX_RELEASES_ENABLED` is the switch for publishing. A real run, `--resume`
included, refuses unless it is exactly `1`; `--dry-run`, `--update-test` and
`--self-test` do not need it. `/cf-ship` passes the value written in its Step B7b:
`0` until the first Linux release, which is run by hand with `1`. Set it back to
`0` there to pause Linux releases.

**Setup, once**

- Two VMPal build VMs: the arm64 build VM and the amd64 build VM (Rosetta).
  Their ids are in `/Volumes/Thi2TB/vmpal-build/linux-vms.conf`, outside git.
- `bash scripts/linux/linux.sh aarch64 setup` and the same with `x86_64` install
  the toolchains. Everything in a VM stays under `/build/Memlore/`; logs,
  listings and bundles come back to
  `/Volumes/Thi2TB/vmpal-build/Memlore/<arm64|amd64>/`.
- On the Mac: Homebrew bash 5 or newer, `jq`, `gh`, `minisign`
  (`brew install minisign`), and the updater key described below.
- `scripts/linux/linux.sh` must pin the AppImage build tools by URL and SHA256
  and pass `--release` to `bundle-guards.sh`. The script checks both and refuses
  to build a bundle it would sign otherwise. Not done yet: `docs/LATER.md`,
  "Linux plan — Phase 8 notes".

**What a run does**

1. It checks the tag, the version, the published macOS release, that `main`
   equals `origin/main` with nothing staged, and that the scripts it runs have no
   uncommitted changes. It then signs and verifies one dummy file, so a missing
   key or a wrong password stops it here.
2. It takes the Linux lock (`~/.vmpal-locks/linux.lock`). If another session
   holds it, the script exits 75 and has changed nothing: wait and run it again.
3. It checks the tag out into a detached worktree under
   `/Volumes/Thi2TB/vmpal-build/Memlore/release-wt/` and builds there, so other
   work in this checkout cannot end up in a release: arm64 first, then amd64. The
   amd64 build runs under Rosetta, about 5 times slower: expect hours.
4. The build secrets (`GDRIVE_CLIENT_ID`, `GDRIVE_CLIENT_SECRET`,
   `GOOGLE_FONTS_API_KEY`, `MEMLORE_MAPKIT_TOKEN`) reach a VM by name only
   (`vmpal exec --env NAME`). The AppImage is repacked and each architecture's
   guards run inside its VM; `SHA256SUMS` records what they checked.
5. The Mac checks those hashes, signs the 4 bundles and verifies every signature
   with `minisign`.
6. It uploads 4 bundles and 4 `.sig` files, downloads each one back and compares
   it. It never overwrites an asset.
7. It commits and pushes `website/updates/linux-latest.json`, then waits until
   `https://memlore.app/updates/linux/latest.json` serves it.

**Work dir and `--resume`**

Each build has its own dir under
`~/Library/Application Support/memlore-release/linux/` (`vX.Y.Z`,
`vX.Y.Z-dry-run`, `vX.Y.Z-update-test-<version>`); `MEMLORE_RELEASE_DIR` replaces
`~/Library/Application Support/memlore-release`. A `.<name>.lock` folder next to
it keeps a second run out until the first one ends.

`--resume` never builds or signs. It reuses the signed set in `release/` after
checking its hashes, its signatures (each one names its own file) and `COMMIT`,
which must be the tag's commit. If the dir is gone but all 8 files are on the
release, it lists them and stops: nothing on this Mac proves which commit they
came from. Add `--trust-release-assets` to accept them.

**When a run fails**

- Before the upload: Linux users keep their current feed. Fix the cause and run
  it again, with `--resume` once the bundles are signed. The build uses the
  tag's own `scripts/linux/`, so a fix there only reaches the next patch.
- An upload was cut short: the script names the asset. Delete that one asset with
  the printed command, then `--resume`.
- The feed commit was not pushed: run the `git push origin <commit>:refs/heads/main`
  command the script prints, then `--resume`. Never a plain `git push`: it would
  publish every other commit on `main`. If the script lists commits instead of a
  command, `main` holds something else too: sort that out by hand first.
- The website deploy failed: repair it, then `--resume`, which only checks the
  live feed.

## Local release (default)

`release-mac-local.sh` and `deploy-web-local.sh` (in
`.coding-friend/skills/cf-ship-custom/scripts/`) read everything from this Mac.
Nothing below is committed, and no script ever prints a secret value.

### `docs/release-secrets/` (gitignored)

The folder is covered by the `/docs/*` rule in `.gitignore`. It holds two
files:

- **`release.secrets`** — `KEY=value` lines (blank lines and `#` comments are
  skipped, one layer of matching quotes is stripped).
- **`AuthKey.p8`** — the App Store Connect API key used for notarization: the
  `AuthKey_<KEY ID>.p8` Apple let you download once, renamed. Its key ID is the
  `APPLE_API_KEY` value below. The script points `APPLE_API_KEY_PATH` at it.

| Local material                              | Mirrors GitHub secret(s)                                               | Notes                                                                                       |
| ------------------------------------------- | ---------------------------------------------------------------------- | ------------------------------------------------------------------------------------------- |
| `release.secrets` → `APPLE_API_ISSUER`      | `APPLE_API_ISSUER`                                                     | Issuer ID (UUID)                                                                            |
| `release.secrets` → `APPLE_API_KEY`         | `APPLE_API_KEY`                                                        | Key ID of `AuthKey.p8`                                                                      |
| `release.secrets` → `GDRIVE_CLIENT_ID`      | `GDRIVE_CLIENT_ID`                                                     | Release value; overrides the dev environment file `build.rs` would otherwise read           |
| `release.secrets` → `GDRIVE_CLIENT_SECRET`  | `GDRIVE_CLIENT_SECRET`                                                 | Same                                                                                        |
| `release.secrets` → `GOOGLE_FONTS_API_KEY`  | `GOOGLE_FONTS_API_KEY`                                                 | Same                                                                                        |
| `release.secrets` → `MEMLORE_MAPKIT_TOKEN`  | `MEMLORE_MAPKIT_TOKEN`                                                 | Same                                                                                        |
| `release.secrets` → `CLOUDFLARE_API_TOKEN`  | `CLOUDFLARE_API_TOKEN`                                                 | Optional, web deploy only. Leave both Cloudflare keys out to use `pnpm exec wrangler login` |
| `release.secrets` → `CLOUDFLARE_ACCOUNT_ID` | `CLOUDFLARE_ACCOUNT_ID`                                                | Optional, web deploy only                                                                   |
| `AuthKey.p8`                                | `APPLE_API_KEY_P8`                                                     | The raw `.p8` file, not base64                                                              |
| `.ci/memlore.provisionprofile`              | `MACOS_PROVISION_PROFILE`                                              | The raw profile, not base64 (see below)                                                     |
| Login keychain identity                     | `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `KEYCHAIN_PASSWORD` | See below                                                                                   |
| `~/.tauri/memlore.key`                      | `TAURI_SIGNING_PRIVATE_KEY`                                            | Updater (minisign) private key                                                              |
| `~/.tauri/memlore.key.password`             | `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`                                   | Its password                                                                                |

Lock the folder down:

```bash
mkdir -p docs/release-secrets
chmod 700 docs/release-secrets
chmod 600 docs/release-secrets/release.secrets docs/release-secrets/AuthKey.p8
git check-ignore -v docs/release-secrets/release.secrets   # must print the /docs/* rule
```

The loader (`_release-materials.sh`) refuses to read the default path unless it
is gitignored, and warns when `release.secrets` is not mode `600`.
`MEMLORE_RELEASE_SECRETS=<path>` points it at another file.

The file is deliberately not given a dot-env style name: a local tooling hook
blocks every shell command whose text contains that suffix, which would block
every command that touches the file.

The loader **parses** the file — it never `source`s or `eval`s it — and exports
only the keys each script asks for: the desktop build gets the six Apple and
build-time keys, never the Cloudflare ones; the web deploy loads only the two
Cloudflare keys, and only after `pnpm web:build`, so the web build runs with no
release secrets.

### Provisioning profile

The existing gitignored `.ci/memlore.provisionprofile` ("Memlore Developer ID")
is the local counterpart of `MACOS_PROVISION_PROFILE`. The script runs the same
checks as the workflow: it must be a Developer ID profile
(`ProvisionsAllDevices`) with at least 30 days of validity left, and it must
list the certificate that signs the app (after a new Developer ID certificate,
create a new profile; macOS refuses to start the app otherwise). Scripts only
read it — they never overwrite or delete it. Renewing it means downloading a new
Developer ID profile and replacing that file by hand.

### Signing identity

The **Developer ID Application** certificate in the login keychain stands in for
`APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD` and `KEYCHAIN_PASSWORD`. The
script picks the first one whose team matches the profile's `TeamIdentifier`
(`security find-identity -v -p codesigning login.keychain`) and exports it as
`APPLE_SIGNING_IDENTITY` — as in CI, it is derived, never configured.

On the first release, codesign asks for access to that key: click **Always
Allow** once, or every later build stops at the same prompt.

### Updater key

`~/.tauri/memlore.key`, `~/.tauri/memlore.key.password` and
`~/.tauri/memlore.key.pub`. The script checks that the `.pub` equals
`plugins.updater.pubkey` in `src-tauri/tauri.conf.json` and verifies the built
`.app.tar.gz.sig` against it before anything is uploaded. **Never regenerate
this key** (see [Updater signing](#updater-signing-minisign)).

Optional: `brew install minisign` for a full signature verification; without it
the script only checks that the signature's key ID matches.

### Toolchain and build cache

The script needs `git`, `gh` (authenticated), `pnpm`, `python3`, `rustup` with
the `aarch64-apple-darwin` and `x86_64-apple-darwin` targets, and Xcode command
line tools. It pins `CARGO_TARGET_DIR` to `src-tauri/target` so the bundle stays
in the repo. The first local universal release build is cold (the release
profile and the x86_64 half were never built here); later releases reuse
`src-tauri/target`. In a checkout with a repo-root `.cargo/config.toml` (the
external SSD, see CONTRIBUTING.md), it unsets `CARGO_TARGET_DIR` instead and
reads the bundle from that `target-dir` (it then also needs `jq`).

### Checking the materials

Run the loader exactly as the scripts do, from the repo root. It prints only key
names — `ok:` / `missing:` for required keys, `optional: NAME set|unset` for
optional ones — and the `bash -c` keeps the exported values out of your shell:

```bash
bash -c 'set -euo pipefail
  source .coding-friend/skills/cf-ship-custom/scripts/_release-materials.sh
  load_release_secrets --optional CLOUDFLARE_API_TOKEN CLOUDFLARE_ACCOUNT_ID -- \
    APPLE_API_ISSUER APPLE_API_KEY GDRIVE_CLIENT_ID GDRIVE_CLIENT_SECRET \
    GOOGLE_FONTS_API_KEY MEMLORE_MAPKIT_TOKEN'
```

Never `cat` the file or `echo` a value to check it. A `missing:` line stops
`/cf-ship`; it never falls back to GitHub Actions. The remaining
materials (`AuthKey.p8`, profile, identity, updater key) are checked at the
start of `release-mac-local.sh`, before any build or GitHub call.

## Windows append

`release-windows-local.sh` (in `.coding-friend/skills/cf-ship-custom/scripts/`)
runs on this Mac, from `main`, after macOS `vX` is published. No GitHub Actions
job builds, tests or releases Windows, and there is no cloud fallback.

```bash
S=.coding-friend/skills/cf-ship-custom/scripts/release-windows-local.sh
bash $S vX.Y.Z --dry-run --ref <ref>   # builds and signs <ref>, publishes nothing

bash $S vX.Y.Z            # the real run
bash $S vX.Y.Z --resume   # continues a run whose installers are already signed
```

A dry run takes its version from `tauri.conf.json` at `<ref>`, not from the tag
argument. Its two installers **are** signed with the real updater key, and stay
in the work dir (`vX.Y.Z-dry-run/release`): delete that folder after the smoke
test, and never share those files.

**When a real run is allowed.** Before the first Windows release the script stops
with `not armed: STOP 1 not approved`, unless
`docs/plans/2026-12-03-windows-desktop/README.md` has a line
`STOP 1 approved: <yyyy-mm-dd>` and a line `Smoke-tested head: <40-digit sha>`,
and the tag contains that commit. Once `website/updates/windows-latest.json` is
committed, Windows has shipped and that check always passes.

**No Authenticode.** The installers have no Microsoft code-signing certificate, so
SmartScreen warns about them. The script adds a note on this to the release body,
between two HTML comments; do not edit those by hand. The minisign signature is
for the in-app updater only and does not change what SmartScreen says.

**Setup, once**

- `bash scripts/windows/vm.sh setup --arch arm64`: cargo-xwin, Homebrew llvm and
  makensis, the Rust targets, the ONNX Runtime for arm64, and the pinned OpenSSL.
  Only OpenSSL needs the Windows VM; a release build does not use the VM.
- Homebrew bash 5 or newer, `jq`, `gh`, `minisign` (`brew install minisign`), the
  updater key and `release.secrets` described above.

**What a run does**

1. It checks that Windows is armed, the tag, the version, that macOS `vX` is
   published and its `latest.json` has exactly the 6 `darwin-*` keys, that the
   version is not lower than the committed feed's, and that `main` equals
   `origin/main` with a clean tree. It then runs
   `pnpm install --frozen-lockfile`, so that the locked Tauri CLI signs, and
   signs and verifies one dummy file.
2. It cross-builds arm64, then x64, with `vm.sh build-release --ref`, from a
   `git archive` of the commit in `/Volumes/Thi2TB/cargo-target/memlore-ref/`.
   Do not run another `vm.sh … --ref` build meanwhile: it uses the same folder
   (the script stops if the tree no longer matches the commit).
3. It checks each raw `memlore.exe`: ARM64 or x64, all four build variables
   present, the live Windows feed URL, no update-test endpoint. The `setup.exe`
   itself is always an x86 program, for both architectures.
4. The Mac signs the 2 installers and verifies each signature with `minisign`.
5. It checks the tag and the macOS release again, uploads 2 installers and 2
   `.sig` files, downloads each one back and compares it. It never overwrites an
   asset, and only reads `latest.json`.
6. It commits and pushes `website/updates/windows-latest.json`, then waits until
   `https://memlore.app/updates/windows/latest.json` serves it.

**Work dir and `--resume`**

Each build has its own dir under
`/Volumes/Thi2TB/cargo-target/memlore-release/windows/` (`vX.Y.Z`,
`vX.Y.Z-dry-run`); `MEMLORE_RELEASE_DIR` replaces
`/Volumes/Thi2TB/cargo-target/memlore-release` and must not be in the home
folder. `--resume` never builds or signs: it checks the hashes, signatures and
commit of the signed set in `release/`, uploads only what is missing, and writes
the same feed again, byte for byte, when that feed is already committed. Keep the
dir until the feed is live: without it there is nothing to resume.

**When a run fails**

- Before the upload: Windows users keep their current feed. Fix the cause and run
  it again, with `--resume` once the installers are signed.
- An upload was cut short: the script names the asset. If the live feed does not
  name `vX`, delete that one asset with the printed command, then `--resume`.
  Once the feed is pushed the script prints no such command: the feed names those
  assets, so never delete one then.
- The feed is pushed but the work dir is gone: do not rebuild and do not delete
  the assets. Repair the website deploy if needed and check by hand that the live
  feed equals `website/updates/windows-latest.json` on `main`. If the installers
  themselves are wrong, take the release back (below).
- The feed commit was not pushed: run the
  `git push --no-follow-tags origin <commit>:refs/heads/main` command the script
  prints, then `--resume`. Never a plain `git push`.
- The website deploy failed: repair it, then `--resume`, which only checks the
  live feed.
- To take a Windows release back, in this order:
  1. Restore the previous feed on `main` (remove the file if this was the first
     Windows release). The deploy of that push fails: its guard refuses a lower
     or missing feed, so the bad feed is still live.
  2. Run `deploy-website.yml` by hand on `main` with `allow_feed_rollback`
     checked, and wait until the live feed no longer names `vX`.
  3. Only then delete the 4 Windows assets.

## Required secrets

These GitHub secrets are read only by `release.yml` and `deploy-web.yml`, which
`/cf-ship` no longer dispatches (`--cloud` was removed on 2026-12-05). The local
materials above mirror them; keep them only if the workflows are kept.

Set at
<https://github.com/Coprimal/memlore/settings/secrets/actions>.

### Code signing

| Secret                       | What it is                                                     | How to produce it                                                                                                                  |
| ---------------------------- | -------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| `APPLE_CERTIFICATE`          | Base64 of the Developer ID Application certificate as a `.p12` | Keychain Access → My Certificates → right-click _Developer ID Application_ → Export as `.p12`, then `base64 -i cert.p12 \| pbcopy` |
| `APPLE_CERTIFICATE_PASSWORD` | The password set while exporting that `.p12`                   | Chosen at export time                                                                                                              |
| `KEYCHAIN_PASSWORD`          | Any random string                                              | Only ever used for a throwaway keychain inside the CI runner                                                                       |

`APPLE_SIGNING_IDENTITY` is deliberately **not** a secret. The workflow reads it
back out of the certificate it just imported, so it cannot drift from the
certificate actually in use.

### Notarization (App Store Connect API key)

| Secret             | What it is                                | How to produce it                                                                                       |
| ------------------ | ----------------------------------------- | ------------------------------------------------------------------------------------------------------- |
| `APPLE_API_ISSUER` | Issuer ID (UUID)                          | App Store Connect → Users and Access → Integrations → App Store Connect API; shown above the keys table |
| `APPLE_API_KEY`    | Key ID (~10 chars)                        | Same table, _KEY ID_ column                                                                             |
| `APPLE_API_KEY_P8` | Base64 of the `AuthKey_*.p8` **contents** | `base64 -i AuthKey_XXXXXXXXXX.p8 \| pbcopy`                                                             |

The `.p8` downloads **once** and Apple will not re-issue it — keep a copy in a
password manager. `APPLE_API_KEY_PATH`, which Tauri actually reads, is a file
path the workflow creates from `APPLE_API_KEY_P8`; it is not a secret.

### Updater signing (minisign)

| Secret                               | What it is                                   | How to produce it                                    |
| ------------------------------------ | -------------------------------------------- | ---------------------------------------------------- |
| `TAURI_SIGNING_PRIVATE_KEY`          | The minisign private key, password-encrypted | `pnpm tauri signer generate -w ~/.tauri/memlore.key` |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | Its password                                 | Chosen at generation time                            |

> **This key cannot be rotated after the first release.** Its public half is
> compiled into every shipped build (`tauri.conf.json` → `plugins.updater.pubkey`)
> and Tauri's updater has no in-band key rotation. Replacing it means every
> existing install silently stops being able to verify updates and has to be
> re-downloaded by hand. Keep the private key and its password in a password
> manager, and **never re-run `signer generate`** for this project.

### Provisioning profile

| Secret                    | What it is                                                                | How to produce it                                                                                                     |
| ------------------------- | ------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------- |
| `MACOS_PROVISION_PROFILE` | Base64 of a **Developer ID** macOS provisioning profile for `app.memlore` | developer.apple.com → Profiles → **+** → Distribution → _Developer ID_, then `base64 -i x.provisionprofile \| pbcopy` |

This one is not optional. `src-tauri/Entitlements.release.plist` declares
`keychain-access-groups`, which Touch ID unlock needs
(`src-tauri/src/commands/keychain.rs`, `BIOMETRY_CURRENT_SET`), and that
entitlement is provisioning-profile restricted: a bundle declaring it without a
valid embedded profile is **killed at spawn on every user's machine**. The
profile is embedded via `tauri.conf.json` → `bundle.macOS.files`, which the
bundler copies in before codesign runs.

Two traps worth knowing:

- It must be a **Developer ID** profile (`ProvisionsAllDevices => true`). A _Mac
  Development_ profile pins `ProvisionedDevices` to specific machines and cannot
  be distributed. The workflow and `release-mac-local.sh` reject the wrong type
  rather than shipping it.
- An **expired** profile produces an app that launches for nobody. The workflow
  and `release-mac-local.sh` fail the build when under 30 days remain.

### Build-time configuration

`src-tauri/build.rs` embeds these into the binary through `option_env!` at
compile time. A build without them still succeeds and still launches — it just
ships with dead Google Drive sync, blank maps and no Google Fonts, which only
users discover. The workflow asserts all four are present before building, and
`release-mac-local.sh` refuses to build while any of them is `missing:`.

| Secret                 | Setup guide                                               |
| ---------------------- | --------------------------------------------------------- |
| `GDRIVE_CLIENT_ID`     | Google Cloud console → OAuth 2.0 Client IDs (Desktop app) |
| `GDRIVE_CLIENT_SECRET` | Same OAuth client                                         |
| `GOOGLE_FONTS_API_KEY` | Google Cloud console → Fonts Developer API                |
| `MEMLORE_MAPKIT_TOKEN` | `scripts/generate-mapkit-token.mjs`                       |

Longer walkthroughs live in `docs/gdrive-oauth-setup.md` and
`docs/mapkit-js-setup.md` — **local-only**, since `docs/` is gitignored. If you
are reading this from a fresh clone, those files are not there; the table above
is self-sufficient.

> 🚨 **Release blocker, not a secret:** the Google Cloud OAuth consent screen
> must be set to **In production**, not **Testing**. A Testing project with an
> External user type issues refresh tokens that expire after **7 days**, so
> every user silently loses Drive sync once a week and has to reconnect. Setting
> the secrets correctly does not fix this — it is a console setting.
>
> Publishing needs no heavyweight review: Memlore requests only `drive.appdata`,
> which Google classifies as **non-sensitive**, so no CASA assessment and no
> annual audit. It does need a Privacy policy URL and a Homepage URL on the
> consent screen. Optional _brand verification_ only affects whether the app
> name and logo appear on Google's consent screen.

### Web deploy (Cloudflare)

| Secret                  | What it is                                                       |
| ----------------------- | ---------------------------------------------------------------- |
| `CLOUDFLARE_API_TOKEN`  | API token allowed to deploy Pages (`memlore-web`) and the Worker |
| `CLOUDFLARE_ACCOUNT_ID` | The Cloudflare account ID                                        |

Read by `deploy-web.yml` only. Locally they are optional: `pnpm exec wrangler login`
works instead.

## Verifying a release

`release-mac-local.sh` already runs `spctl`, `xcrun stapler validate`, `lipo`
and the entitlement and embedded-profile checks on the local bundle before it
publishes. Then check the published release:

```bash
# Four assets, isDraft=false, isPrerelease=false.
gh release view <tag> --json assets,isDraft,isPrerelease

# latest.json must carry a non-empty signature for the platform key the app
# looks up. An empty one is the silent failure mode of updater signing: the
# release looks complete and every client rejects the update.
gh release download <tag> -p latest.json -O - | python3 -m json.tool

# On a Mac that has never built this app — mount the dmg, then:
APP="$(mount | sed -n 's/.* on \(\/Volumes\/Memlore[^ ]*\) .*/\1/p' | head -1)/Memlore.app"
spctl -a -vv -t install "$APP"                      # expect: accepted, Notarized Developer ID
lipo -archs "$APP/Contents/MacOS/Memlore"           # expect: x86_64 arm64
codesign -d --entitlements - "$APP" | grep -c keychain-access-groups   # expect: 1
ls "$APP/Contents/embedded.provisionprofile"        # must exist, or Touch ID is dead
```

Then check in the installed app: Drive sync connects, the map view renders, and
`Memlore > Check For Updates…` reports the right state.

Pushing a tag starts nothing. If a local run fails, fix the cause and run
`release-mac-local.sh <tag>` again, adding `--resume` when it died after
creating the draft release (the draft is deleted, never the tag). A release
that is already published is never rebuilt: ship the next patch, which becomes
`/releases/latest`. A fix that needs a code change also ships as the next
patch: the tag never moves, and `bump-info.sh` then sees the pushed but
unreleased tag as the latest and offers the next patch.
