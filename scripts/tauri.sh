#!/usr/bin/env bash
# Dispatch the Tauri CLI from the repo root.
# `dev` and `build --debug` get the dev identity ("Memlore Dev",
# app.memlore.dev); see the block above the exec at the end.
# `build` pins CARGO_TARGET_DIR so the bundle stays under src-tauri/target,
# unless this checkout has a repo-root .cargo/config.toml (its own target-dir,
# e.g. the external SSD): then it unsets the variable so the config wins.
# `dev` does not: it follows the Cargo config. An inherited
# CARGO_TARGET_DIR still wins for dev, because the environment outranks config.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
tauri="$root/node_modules/.bin/tauri"

if [ ! -x "$tauri" ]; then
  echo "error: run pnpm install at the repo root first" >&2
  exit 1
fi

if [ "${1:-}" = "build" ]; then
  if [ -f "$root/.cargo/config.toml" ]; then
    # Bundles land in that target-dir:
    # <target-dir>/release/bundle/macos/Memlore.app.
    unset CARGO_TARGET_DIR
  else
    # Leave this pin. Release bundles stay at
    # src-tauri/target/release/bundle/macos/Memlore.app.
    export CARGO_TARGET_DIR="$root/src-tauri/target"
  fi
fi

# Dev identity: `dev` and `build --debug`/`-d` run as "Memlore Dev"
# (identifier app.memlore.dev) with their own vault, Keychain item, MCP socket
# and iCloud folder, so they never touch the installed app's real journal.
# Release builds (no --debug) keep tauri.conf.json alone. For `build`,
# MEMLORE_PROD_IDENTITY=1 keeps the production identity (only
# scripts/build-signed-app.sh, for Touch ID QA).
dev_config="$root/src-tauri/tauri.dev.conf.json"
use_dev_config=false
case "${1:-}" in
  dev)
    use_dev_config=true
    ;;
  build)
    if [ "${MEMLORE_PROD_IDENTITY:-}" != "1" ]; then
      for arg in "${@:2}"; do
        [ "$arg" = "--" ] && break
        if [ "$arg" = "--debug" ] || [ "$arg" = "-d" ]; then
          use_dev_config=true
          break
        fi
      done
    fi
    ;;
esac

cd "$root"
if [ "$use_dev_config" = true ]; then
  exec "$tauri" "$1" --config "$dev_config" "${@:2}"
fi
exec "$tauri" "$@"
