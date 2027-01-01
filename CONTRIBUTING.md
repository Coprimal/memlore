# Contributing to Memlore

Thanks for helping. Memlore is a local-first, privacy-first journal: no telemetry, no developer-hosted user data, no "phone-home" features.

## Setup

Prerequisites: Rust 1.89+, Node.js 20+, pnpm 9+, and [Tauri's native deps](https://tauri.app/start/prerequisites/).

```bash
git clone https://github.com/Coprimal/memlore.git
cd memlore
pnpm install
pnpm tauri dev
```

Optional: copy `.env.example` to `.env` for Google Drive OAuth in development.

`pnpm tauri dev` and `pnpm tauri build --debug` run as **Memlore Dev** (identifier `app.memlore.dev`, from `src-tauri/tauri.dev.conf.json`, which `scripts/tauri.sh` adds). They have their own vault, Keychain item, MCP socket, login item and iCloud folder (`Memlore Dev`), so they never touch an installed Memlore. Only those two commands do this: `cargo run`, `cargo tauri dev`, `pnpm exec tauri dev` or a flag before the subcommand (`pnpm tauri -v build --debug`) skip `scripts/tauri.sh` and build as `app.memlore`, which opens your real vault. The first run lands on onboarding. Connect Google Drive in dev only with a throwaway account: Drive app data belongs to the OAuth client, not the app identity, so a dev build on your real account sees your real cloud vault. `scripts/reset-machine.sh` resets the dev build only. `MEMLORE_PROD_IDENTITY=1` (production identity for a debug build) exists only for `scripts/build-signed-app.sh`.

### Local bundle

```bash
pnpm tauri build --no-sign --bundles app            # release: Memlore.app
pnpm tauri build --debug --no-sign --bundles app    # debug: Memlore Dev.app
```

Both flags are needed: the release config wants an updater signing key and a provisioning profile, which are not in the repo. Signed bundles come from CI on a `v*` tag, or from `scripts/build-signed-app.sh` for maintainers with the certificate. That script is also the only way to test Touch ID unlock; read its header before touching signing.

## Cargo build cache

`src-tauri/Cargo.toml` keeps debug builds small (a default macOS debug target grows past 10 GB):

```toml
[profile.dev]
opt-level = 1
split-debuginfo = "off"     # no per-codegen-unit .o files
incremental = false         # no incremental cache (GBs per crate)

[profile.dev.package."*"]
debug = "line-tables-only"  # dependencies keep file:line backtraces
incremental = false
```

`~/.cargo/config.toml` (once per machine, outside git) holds the **same** profile and no `target-dir`. Profiles that differ make Cargo build every dependency twice.

- Each checkout builds into its own folder on the external SSD (below). Without that config, builds use `src-tauri/target`.
- Delete the old `src-tauri/target` after switching to the SSD.
- Build one project at a time (Cargo locks the directory).

### Target on the external SSD (one folder per checkout)

Every checkout builds on an external SSD, to free space on the internal disk: a repo-root `.cargo/config.toml` (gitignored) sets its `target-dir`. That covers `pnpm tauri dev`, `cargo test`, `cargo clippy`, rust-analyzer, `pnpm tauri build`, `scripts/build-signed-app.sh` and the release script. Use one folder per checkout (the main checkout and each worktree), never a shared one:

```sh
cp .cargo/config.toml.example .cargo/config.toml   # set the folder for this checkout
mkdir -p /Volumes/Thi2TB/cargo-target/memlore   # main checkout; a worktree uses memlore-<worktree>
```

Cargo reads config files from the current directory upward, and `$HOME` has the lowest priority. This `target-dir` therefore applies whether you run from the repo root or from `src-tauri/`. Check it in `src-tauri/`:

```sh
cargo metadata --no-deps --format-version 1 | jq -r .target_directory
```

An environment `CARGO_TARGET_DIR` still overrides both, so do not prefix commands with `CARGO_TARGET_DIR=src-tauri/target` in such a checkout. `scripts/tauri.sh` (`pnpm tauri build`), `scripts/build-signed-app.sh` and `release-mac-local.sh` unset it when `.cargo/config.toml` exists, and pin `src-tauri/target` otherwise. The bundle then lands at `<target-dir>/release/bundle/macos/Memlore.app` (`<target-dir>/universal-apple-darwin/release/bundle/` for a release).

Unplug and replug: macOS mounts the volume at `/Volumes/Thi2TB` again. The path and Cargo's fingerprints stay valid, so the next build reuses the cache. While the SSD is out, builds fail: `/Volumes` is root-owned, so Cargo cannot create the path. Nothing falls back to the internal disk. Plug the SSD in and rerun.

- **The SSD mounts as `Thi2TB 1`:** another volume with the same name is mounted. Eject that one (`diskutil list`, `diskutil unmount`), then remount the SSD so it gets `/Volumes/Thi2TB` back.
- **The volume was renamed:** update `target-dir` in `.cargo/config.toml`.
- **Builds still go to the internal disk:** `CARGO_TARGET_DIR` is set in the environment (`echo $CARGO_TARGET_DIR`), or the config is not at the checkout root.
- **Free space:** run `cargo sweep` in `src-tauri/`. It follows the same config. After a desktop release, `/cf-ship` runs `release-mac-local.sh vX.Y.Z --clean-local`, which runs `cargo sweep --time 7` once vX.Y.Z is published and latest (skipped when the SSD is not mounted). You can also delete the checkout's folder under `/Volumes/Thi2TB/cargo-target/`. `cargo clean` / `pnpm cargo:clean` only clears the checkout's own target folder.
- **Spotlight** indexes the SSD. If the SSD holds only caches, `sudo mdutil -i off /Volumes/Thi2TB` stops that (optional).

`node_modules` stays on the internal disk. pnpm hardlinks it from its store, so a copy on another volume would take more space, not less. `~/.tauri` holds updater signing keys, not a cache.

## Cross-platform development

macOS is the shipping desktop OS. Linux and Windows plug into the same code through a small set of seams, so an OS port fills in a seam instead of adding `cfg!(target_os = "macos")` checks:

| Seam                             | Where                                                                                        | What each OS plugs in                                                                      |
| -------------------------------- | -------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------ |
| Platform detection and OS traits | `src/lib/platform.ts` (`detectPlatform`, `osTraits`, `capabilities`)                         | Window chrome, unlock kind, photo source, modifier key                                     |
| Shortcut labels                  | `src/lib/shortcutLabel.ts`                                                                   | `⌘` on macOS, `Ctrl+` elsewhere                                                            |
| Per-OS UI copy                   | `unlockLabelKeys`, `photoLibraryLabelKeys` in `src/lib/platform.ts`                          | Unlock and picker labels per OS                                                            |
| Window chrome                    | `src-tauri/tauri.{linux,windows}.conf.json`, `WindowControls.tsx`, `WindowResizeHandles.tsx` | Custom title-bar controls and resize strips off macOS                                      |
| OS key store                     | `src-tauri/src/os_key_store/` (`OsKeyStore`, `backend()`)                                    | Touch ID Keychain on macOS; Secret Service (Linux) and Windows Hello (Windows) to come     |
| Video backend                    | `src-tauri/src/video_backend/` (`transcode_availability`, `transcode`)                       | AVFoundation on macOS; a system or downloaded H.264 encoder elsewhere                      |
| Photo picker                     | `pick_images_from_library` / `pick_videos_from_library` in `src-tauri/src/commands/media.rs` | PHPicker on macOS, a Pictures-folder dialog elsewhere                                      |
| MCP socket                       | `default_mcp_socket_path` in `src-tauri/src/app_identity.rs`                                 | Application Support on macOS, `$XDG_DATA_HOME` on Linux, a named pipe on Windows (to come) |
| Update feed                      | `update_endpoint()` in `src-tauri/src/commands/updater.rs`, `scripts/update-feed.ts`         | GitHub `latest.json` on macOS, `https://memlore.app/updates/<os>/latest.json` elsewhere    |
| CLI `PATH`                       | `src-tauri/src/ai/providers/cli/runtime.rs`                                                  | Per-OS install prefixes                                                                    |

### Linux development

**On a Linux machine.** Ubuntu 22.04 or newer. Install the native packages, then Rust, Node and pnpm as in [Setup](#setup), and run `pnpm install` and `pnpm tauri dev` (the same "Memlore Dev" identity, with its data in `~/.local/share/app.memlore.dev`):

```sh
sudo apt install build-essential pkg-config curl file git perl patchelf xdg-utils \
  libwebkit2gtk-4.1-dev libgtk-3-dev libsoup-3.0-dev libjavascriptcoregtk-4.1-dev \
  libayatana-appindicator3-dev librsvg2-dev libdbus-1-dev libssl-dev libxdo-dev libasound2-dev \
  libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev gstreamer1.0-plugins-good gstreamer1.0-plugins-bad
```

**On the maintainer's Mac.** Linux builds and tests (arm64 and x64) run through `scripts/linux/linux.sh`, in two shared VMPal build VMs (Ubuntu 22.04, the glibc 2.35 baseline): the arm64 build VM, and the amd64 build VM, which runs through Rosetta and is about 5× slower. Their ids are in `/Volumes/Thi2TB/vmpal-build/linux-vms.conf` (outside git), and their disks live on the external SSD, like the macOS build cache above. It needs bash 5 or newer (Homebrew bash):

```sh
bash scripts/linux/linux.sh aarch64 setup              # apt packages and toolchain in the existing build VM
bash scripts/linux/linux.sh aarch64 check              # cargo check, then clippy (report only)
bash scripts/linux/linux.sh aarch64 test               # build + tests, zero warnings
bash scripts/linux/linux.sh aarch64 bundle --mode dev  # AppImage + .deb of Memlore Dev; also rc and update-test
bash scripts/linux/linux.sh aarch64 sweep              # clean old build output (cargo sweep)
```

Use `x86_64` for x64. `linux.sh aarch64 test-keyring` runs the ignored Secret Service tests on a throwaway keyring. One more subcommand, `test-media`, comes with the GStreamer work.

- **Nothing is mounted.** Each run copies in the tracked and not-ignored files of `src-tauri`, `scripts/linux` and `package.json`, plus the Mac-built `dist/` (no dotenv file, no build output). It builds in the VM under `/build/Memlore/` as a non-root account, and copies logs, listings and bundles back to `/Volumes/Thi2TB/vmpal-build/Memlore/<arm64|amd64>/`.
- **pnpm and Node run only on the Mac**: Vitest, and the frontend build before a bundle.
- **One Linux VM at a time.** Every run holds `~/.vmpal-locks/linux.lock`. A held lock exits with 75: wait, then run it again.
- **Bundle guards.** `bundle` fails on a file outside the committed list `scripts/linux/appdir-usrlib-<arch>.txt`, and on anything named in `scripts/linux/excluded-codecs.txt`. A deliberate change to that list is written by a dev bundle run with `MEMLORE_WRITE_APPDIR_ALLOWLIST=1` and reviewed by a person.
- **Signing stays on the Mac.** Build-VM bundles are unsigned and the updater key never enters a VM. The Linux release script (to come) signs after the AppImage is repacked.

GUI smoke tests of those builds run in a separate, test-only Linux VM through `scripts/linux/smoke-vm.sh`: `lock --purpose <text>` first, `unlock` when done, with `MEMLORE_VMPAL_SESSION` on every call and `--vm` or `MEMLORE_LINUX_VM` for `cp` and `exec`. Nothing is ever built there.

**Video playback on Linux.** The AppImage uses only the GStreamer plugins it ships: it plays VP9/WebM, not H.264 or HEVC, and no package installed on the system changes that. The `.deb` uses the system's plugins, so what it plays depends on them.

There is no CI for Linux, x64 or Windows checks: every check runs on the maintainer's Mac. Maintainers keep a feature × OS parity table locally and update it with every desktop change.

### Windows development

Every Windows binary, arm64 and x64, is cross-built on the maintainer's Mac through `scripts/windows/vm.sh`, never on GitHub Actions. The Windows VM (Windows 11 on ARM64) runs the tests and the installers. It compiles only the pinned OpenSSL. The x64 test PC only runs finished installers.

The Mac side uses:

- **cargo-xwin** with Homebrew `llvm`: the MSVC CRT and Windows SDK, cached in `/Volumes/Thi2TB/cargo-target/xwin-cache`.
- **makensis** (Homebrew): builds the NSIS `setup.exe`.
- **A prebuilt static OpenSSL** per target, in `/Volumes/Thi2TB/cargo-target/memlore-openssl/<triple>/`. When `Cargo.lock` bumps `openssl-src`, set `$OpenSslVersion` and `$OpenSslSha256` in `scripts/windows/vm-setup.ps1` to the new version, then rerun `vm.sh setup`. Until then, builds stop with an error.
- **ONNX Runtime**, arm64 only: Microsoft's official win-arm64 release, linked dynamically, because `ort-sys` downloads x64 objects for that target. The arm64 installer ships `onnxruntime.dll` next to `memlore.exe`. x64 links it statically.
- **The Visual C++ runtime**: Microsoft's redistributable DLLs, shipped next to `memlore.exe` because a fresh Windows has none. Every build checks that `memlore.exe` and the DLLs next to it import nothing else that Windows lacks (the x64 build imports `directml.dll` and `dxcore.dll`, so it starts on Windows 10 2004, build 19041, or newer). When Microsoft ships a security update of the runtime, raise the `VCRT_*` pins in `scripts/windows/vm.sh`, then rerun `vm.sh setup`.

VMs are named by role. The script takes their VMPal names from the environment only: `MEMLORE_WIN_VM` (the Windows VM) and `MEMLORE_WIN_X64_PC` (the x64 test PC, for `install --pc`).

```sh
bash scripts/windows/vm.sh setup --mac-only          # Mac toolchains; without the flag also the VM and OpenSSL
bash scripts/windows/vm.sh check --arch arm64        # or --arch x64; no VM needed. `clippy` works the same way
bash scripts/windows/vm.sh test --arch arm64         # runs in the Windows VM; --package <crate> for one crate
bash scripts/windows/vm.sh example <name>            # builds an example, copies it to the VM's Downloads
bash scripts/windows/vm.sh build-debug --arch arm64  # NSIS installer of "Memlore Dev" (app.memlore.dev)
bash scripts/windows/vm.sh build-rc --arch arm64     # release profile (app.memlore); also build-release
bash scripts/windows/vm.sh install                   # copies the installer to the VM's Downloads
bash scripts/windows/vm.sh disk                      # the VM's free space and the size of C:\Build\Memlore
```

A run succeeded only when its last line is `WIN OK <mode> <arch>`.

`test` cross-builds the Rust test executables on the Mac, copies them with their fixtures to `C:\Build\Memlore\test` in the VM and runs them there. It refuses a VM that is stopped or in use. Vitest does not run on Windows. Test code compiles only in `test`: `check` covers the library and the binaries.

Disk budget: 10 to 15 GB per architecture in the checkout's target folder (`<triple>/`), 1.1 GB for the xwin cache, 126 MB for OpenSSL and 75 MB for ONNX Runtime. The VM needs about 1.2 GB, all under `C:\Build\Memlore`. Free the Mac side with `cargo sweep`, as above.

## UI playground (`mockup/`)

The real app UI over a mocked Tauri backend and fake-data scenarios, without compiling Rust:

```bash
pnpm mockup:dev   # http://localhost:5175, pick a scenario or use ?scenario=<id>
```

Never change `src/` to make the mockup happy; fix `mockup/mocks/` instead. See [`mockup/README.md`](mockup/README.md).

## Web companion (`web/`)

`web.memlore.app`: the same `src/App.tsx` over a browser backend that talks to Google Drive directly, plus a small OAuth Worker in `workers/web-auth/`.

Extra toolchain:

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version =0.2.118 --locked   # must match Cargo.lock
```

`scripts/web-wasm.sh --check-only` verifies the installed version.

### Run it locally

One-time setup:

1. In the Google Cloud project of your desktop dev client, create a **Web application** OAuth client with origin `http://localhost:5176` and redirect URI `http://localhost:5176/api/oauth/callback`. Step by step: [`docs/gdrive-oauth-setup.md` → Web client](docs/gdrive-oauth-setup.md#web-client-only-for-the-web-companion-web). It must be the same project, or the web sees an empty Drive.
2. Create `workers/web-auth/.dev.vars` (gitignored; the web does not read the desktop's env file) with that client's credentials and a fresh cookie key:

   ```
   GOOGLE_CLIENT_ID=...       # the Web client, not the Desktop one
   GOOGLE_CLIENT_SECRET=...
   COOKIE_KEY=...             # openssl rand -base64 32
   ```

   Without it, sign-in fails with `500` on `/api/oauth/start`.

Then one command runs the OAuth Worker (:8787) and the web app (:5176) together, each with a coloured prefix. Ctrl+C stops both:

```bash
pnpm web:local          # hot reload, for coding (no CSP headers)
pnpm web:local --prod   # production bundle + the CSP from web/static/_headers, for testing
pnpm web:local --var WEB_WRITES_ENABLED:1   # extra args go to the Worker: here, writes on
```

Open `http://localhost:5176` in Chrome or Firefox (not `127.0.0.1`). The web app calls the Worker under `/api` on the same origin, as in production, so it never works without it. Test with `--prod` before shipping. To run the two halves in separate terminals instead: `pnpm web-auth:dev` and `pnpm web:dev` (or `pnpm web:build && pnpm web:preview`). `pnpm web:local` and `pnpm web-auth:dev` stop this repo's earlier local runs on those ports; another program there is reported, not killed.

Signing in with your real Google account opens your real vault; test writes with a throwaway account and vault.

### Web tests

```bash
pnpm web:test                 # isolated from the desktop `pnpm test`
cd src-tauri && cargo test golden_
```

- `*.wasm.test.ts` files run against the real WASM core.
- If the envelope or outbox format changes, regenerate the golden fixtures (`MEMLORE_REGEN_FIXTURES=1 pnpm web:fixture:envelopes`, `pnpm web:fixture:outbox`) and make sure both commands above pass.

## Releasing

Maintainers ship with `/cf-ship --mac` (desktop, `v*` tags) or `/cf-ship --web` (web companion, `web-v*` tags). The web is deployed only from a `web-v*` tag. See [`.coding-friend/skills/cf-ship-custom/README.md`](.coding-friend/skills/cf-ship-custom/README.md).

## Repository home

The repository lives at [`Coprimal/memlore`](https://github.com/Coprimal/memlore) since 2026-11-19. It was `MemloreApp/memlore` before that, and `dinhanhthi/memlore` before v0.2.3. The website stays at `memlore.app` (GitHub Pages custom domain on this repo).

Installed desktop builds keep the update URL they shipped with: `github.com/MemloreApp/memlore/releases/latest/download/latest.json` (v0.2.3 to v0.2.7) or the `dinhanhthi/memlore` one (older). Builds up to v0.2.5 with the beta setting also read `api.github.com/repos/<old owner>/memlore/releases?per_page=1`. All of them reach this repo **only through GitHub's redirect**, so:

- Never create a repository named `memlore` under `MemloreApp` or `dinhanhthi`. It replaces the redirect, and those builds stop updating (or read someone else's `latest.json`).
- Never delete or rename the `MemloreApp` organization or the `dinhanhthi` account. A freed name can be claimed by anyone.
- Never rotate the updater `pubkey` in `src-tauri/tauri.conf.json`, or installed builds can no longer verify updates.
- Deploy `workers/stats` (`dl.memlore.app`) only from a commit whose `REPO` names the current owner, and only after a transfer has happened.
- After any repository move, check that the CLA Assistant still points at this repository.

Check that the old update URLs still resolve (each prints `200`):

```bash
for o in MemloreApp dinhanhthi; do
  curl -sL -o /dev/null -w "$o %{http_code}\n" "https://github.com/$o/memlore/releases/latest/download/latest.json"
  curl -sL -o /dev/null -w "$o api %{http_code}\n" "https://api.github.com/repos/$o/memlore/releases?per_page=1"
done
```

## How we work

1. Open an issue (or comment on one) before large changes.
2. Branch from `main`: `feat/…`, `fix/…`, or `docs/…`.
3. One concern per PR. Describe what changed, why, and how you tested it.

## Code

- **TypeScript / React:** functional components, no `any`. Components never call Tauri `invoke()` directly; use hooks in `src/hooks/`.
- **Rust:** one command, one job. All DB access goes through `src-tauri/src/db/`. Commands return `Result<T, String>`.
- **UI:** semantic Tailwind tokens (`bg-panel-1`, `text-fg`, …), never hex colors. Use `<Button>`, `<Modal>` and `<Tooltip>` from `src/components/common/`. Lucide icons sized with `className="size-*"`.
- **i18n:** strings live in `src/locales/{en,vi}/`. Add or remove keys in **both** locales.
- **Privacy:** never send journal content to a server we control. AI stays user-configured.

## Tests

No `.test.tsx` component tests. Cover hooks, stores, utilities and Rust commands.

```bash
pnpm test
cd src-tauri && cargo test
pnpm exec playwright test    # e2e, when the change needs it
```

Frontend tests mock `invoke()`; Rust DB tests use in-memory SQLite; video thumbnail tests need `ffmpeg` (`brew install ffmpeg`).

## Commits

One conventional line, no body: `feat: …`, `fix: …`, `docs: …`, `style: …`, `refactor: …`, `test: …`, `chore: …`, with an optional scope (`fix(sync): …`).

## Licensing of contributions

Memlore is licensed under [AGPL-3.0-or-later](LICENSE) with an [additional permission](LICENSE-ADDITIONAL-PERMISSION.md) for app-store distribution. Contributions are accepted under the [Memlore Contributor License Agreement](legal/CLA.md) (CLA). You keep the copyright in your work; the CLA grants the maintainer a broad, irrevocable licence to use, sublicense and distribute it under any terms, including app-store and proprietary terms, plus a patent licence. This keeps the project able to ship the desktop, web and mobile apps however distribution requires, while your contribution stays public under AGPL-3.0-or-later with the additional permission.

- **How to sign:** on your first pull request, the CLA Assistant bot posts a comment. Click the link in that comment, sign in with GitHub, and accept the CLA. You sign once, and it covers your later pull requests.
- **Contributing for an employer:** if your employer may own what you write, have it sign the [entity CLA](legal/CLA-entity.md) and list you in its Schedule A, or get its written permission, before you open a pull request.
- Pull requests without a signed CLA are not merged.
