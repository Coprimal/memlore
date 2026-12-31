# Vendored: tinyasr

- Upstream: https://github.com/dkaraush/tinyasr
- Commit: `c2e03f26442ab2e4b9e14c3919a85eede2f86d84` (2026-12-29)
- Licence: Apache-2.0 (`LICENSE`), in force upstream since 2026-12-29. The crates.io release `tinyasr` 0.1.0 is GPL-3.0-or-later and has an older API: do not switch to it.
- Copied: `src/`, `include/`, `LICENSE`, `Cargo.toml`. Not copied: `README.md`, `models/`, `web/`, the benchmark files. A git dependency would fetch about 2 GB on every build machine.

## Edits

Only `Cargo.toml` differs from upstream, each edit marked `Memlore:`:

- `crate-type = ["rlib"]` (no `staticlib`)
- `rust-version = "1.89"` (AVX-512 intrinsics)
- `readme` key removed (the file is not copied)
- `[profile.release]` removed (ignored outside the workspace root)
- `[lints.rust] warnings = "allow"` (lints of path crates are not capped)

`rustfmt.toml` and this file are new. Never add `publish = false`: `src-tauri/about.toml` and `src-tauri/deny.toml` skip private crates, so the Apache notice and the licence check would silently disappear.

## Updating

1. Copy the same paths from the new commit and redo the `Cargo.toml` edits.
2. Check that `git hash-object` of every copied file except `Cargo.toml` equals its hash in upstream's `git ls-tree -r <commit>`.
3. Run the ignored real-model test `ai::speech::recognizer::tests::recognizes_supplied_recording` in `memlore-engine` on macOS, and `scripts/linux/linux.sh <arch> test-speech <mac dir>` on Linux.
