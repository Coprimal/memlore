#!/usr/bin/env bash
#
# Guards of one Linux bundle pair (AppImage + .deb). `scripts/linux/linux.sh
# bundle` runs this in every mode, inside the Linux build VM that built the
# bundles, after its stamp and identity checks and the AppImage repack, and
# before the --out copy, so the bytes the Mac collects are the guarded bytes.
# Linux plan, task 1.3.
#
#   bash scripts/linux/bundle-guards.sh <bundle dir> [--update-test] [--release] [--write-allowlist]
#
# <bundle dir> is <target>/<triple>/<debug|release>/bundle: the debug profile
# is the dev identity, the release profile rc (update-test with --update-test).
# --write-allowlist (dev only) copies the usr/lib listing to the committed
# allow-list instead of comparing. --release (rc only, task 8.1) adds the
# openh264 static-link check.
#
# linux.sh sets:
#   MEMLORE_GUARD_VERSION      the version both bundle names carry
#   MEMLORE_GUARD_DEB_DEPENDS  tauri.linux.conf.json's bundle.linux.deb.depends, joined with ", "
#   MEMLORE_GUARD_LISTINGS     the build VM's dir holding linux.sh's AppDir listings
#                              appdir-{before,after,usrlib}-<mode>-<arch>.txt
#   MEMLORE_GUARD_ARCH         the bundle's arch (aarch64|x86_64): the allow-list and listings
#
# Tools: bash, coreutils, dpkg-deb, strings/objdump (binutils), ldd, and cargo
# for --release. No VM, no vmpal.
set -euo pipefail

# An orphan library fails the guard (STOP L1, 2026-12-28).
# linux.sh never overrides it.
ORPHANS_FAIL=1

fail() {
  echo "error: bundle guard: $*" >&2
  exit 1
}
say() { echo "==> guard: $*"; }

[ $# -ge 1 ] || fail "usage: bundle-guards.sh <bundle dir> [--update-test] [--release] [--write-allowlist]"
bundle_dir="$1"
shift
update_test=0 release=0 write_allowlist=0
while [ $# -gt 0 ]; do
  case "$1" in
    --update-test) update_test=1 ;;
    --release) release=1 ;;
    --write-allowlist) write_allowlist=1 ;;
    *) fail "unknown argument $1" ;;
  esac
  shift
done

version="${MEMLORE_GUARD_VERSION:?MEMLORE_GUARD_VERSION is not set}"
deb_depends="${MEMLORE_GUARD_DEB_DEPENDS:?MEMLORE_GUARD_DEB_DEPENDS is not set}"
listings="${MEMLORE_GUARD_LISTINGS:?MEMLORE_GUARD_LISTINGS is not set}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
arch="${MEMLORE_GUARD_ARCH:?MEMLORE_GUARD_ARCH is not set}"
codecs="$here/excluded-codecs.txt"
allowlist="$here/appdir-usrlib-$arch.txt"
# shellcheck source=scripts/linux/appimage-exec.sh
source "$here/appimage-exec.sh"

case "$(basename "$(dirname "$bundle_dir")")" in
  debug) mode=dev product="Memlore Dev" ;;
  release) mode=rc product="Memlore" ;;
  *) fail "$bundle_dir is not a <debug|release>/bundle dir" ;;
esac
if [ "$update_test" = 1 ]; then
  [ "$mode" = rc ] || fail "--update-test needs a release-profile bundle dir"
  mode=update-test
fi
[ "$release" = 0 ] || [ "$mode" = rc ] || fail "--release is for rc bundles only"
[ "$write_allowlist" = 0 ] || [ "$mode" = dev ] || fail "--write-allowlist is for dev bundles only"
[ -f "$codecs" ] || fail "no $codecs"

one() {
  local found
  found="$(find "$1" -maxdepth 1 -type f -name "$2" 2>/dev/null || true)"
  if [ -z "$found" ] || [ "$(printf '%s\n' "$found" | wc -l)" -ne 1 ]; then
    fail "expected exactly one $2 in $1, found: ${found:-none}"
  fi
  printf '%s\n' "$found"
}

appimage="$(one "$bundle_dir/appimage" '*.AppImage')"
deb="$(one "$bundle_dir/deb" '*.deb')"
say "$mode $arch: $(basename "$appimage"), $(basename "$deb")"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/appimage" "$tmp/deb"
(cd "$tmp/appimage" && extract_appimage "$appimage" "$arch")
A="$tmp/appimage/squashfs-root"
dpkg-deb -x "$deb" "$tmp/deb"
D="$tmp/deb"

mapfile -t globs < <(grep -v '^$' "$codecs" || true)
[ "${#globs[@]}" -gt 0 ] || fail "$codecs is empty"
is_codec() {
  local g
  for g in "${globs[@]}"; do
    # shellcheck disable=SC2053 # $g is a glob on purpose
    [[ "$1" == $g ]] && return 0
  done
  return 1
}

is_elf() {
  [ -f "$1" ] && [ ! -L "$1" ] && [ "$(head -c 4 "$1" | tr -d '\0')" = $'\177ELF' ]
}

# Every ELF of the AppDir, then of the deb.
: >"$tmp/elfs-appimage"
: >"$tmp/elfs-deb"
while IFS= read -r -d '' f; do
  if is_elf "$f"; then printf '%s\n' "$f" >>"$tmp/elfs-appimage"; fi
done < <(find "$A" -type f -print0)
while IFS= read -r -d '' f; do
  if is_elf "$f"; then printf '%s\n' "$f" >>"$tmp/elfs-deb"; fi
done < <(find "$D" -type f -print0)

# 0. The x86_64 AppImage still has its type-2 marker: a copy zeroed for the
# amd64 build VM (appimage-exec.sh) can never ship.
if [ "$arch" = x86_64 ]; then
  marker="$(appimage_marker "$appimage")"
  [ "$marker" = "41 49 02" ] || fail "$(basename "$appimage") has \"$marker\" at offset 8, not the AppImage marker 41 49 02"
  say "AppImage type-2 marker: $marker at offset 8"
fi

# 1. ldd: no unresolved library in any AppDir ELF.
: >"$tmp/notfound"
while IFS= read -r f; do
  ldd "$f" >"$tmp/ldd" 2>&1 || true
  if grep -q 'not found' "$tmp/ldd"; then
    grep 'not found' "$tmp/ldd" | sed "s|^[[:space:]]*|${f#"$A"/}: |" >>"$tmp/notfound"
  fi
done <"$tmp/elfs-appimage"
[ ! -s "$tmp/notfound" ] || fail "ldd: unresolved libraries in the AppImage:
$(cat "$tmp/notfound")"
say "ldd: $(wc -l <"$tmp/elfs-appimage") AppImage ELFs, no \"not found\""

# 2. No libwayland-client (the repack drops it; the host provides it).
wayland="$(find "$A" -name 'libwayland-client*' ! -type d)"
[ -z "$wayland" ] || fail "the AppImage still bundles: $wayland"
say "no libwayland-client"

# 3. No file matching excluded-codecs.txt (encumbered codecs, and plugins the
# app cannot use: STOP L1 (h), 2026-12-28).
: >"$tmp/codecs"
while IFS= read -r -d '' f; do
  if is_codec "${f##*/}"; then printf '%s\n' "${f#"$A"/}" >>"$tmp/codecs"; fi
done < <(find "$A" ! -type d -print0)
[ ! -s "$tmp/codecs" ] || fail "the AppImage contains excluded codecs:
$(cat "$tmp/codecs")"
say "no excluded codec (${#globs[@]} patterns)"

# 4. glibc baseline: no GLIBC_ symbol version above 2.35.
: >"$tmp/glibc"
while IFS= read -r f; do
  objdump -T "$f" >"$tmp/dyn" 2>/dev/null || true
  grep -o 'GLIBC_[0-9][0-9.]*' "$tmp/dyn" | sed "s|^GLIBC_|${f#"$tmp"/} |" >>"$tmp/glibc" || true
done < <(cat "$tmp/elfs-appimage" "$tmp/elfs-deb")
max="$(cut -d ' ' -f 2 "$tmp/glibc" | sort -Vu | tail -n 1)"
[ -n "$max" ] || fail "no GLIBC_ symbol version found in any ELF"
if [ "$(printf '%s\n' 2.35 "$max" | sort -V | tail -n 1)" != 2.35 ]; then
  fail "GLIBC_$max is above the 2.35 baseline:
$(awk -v m="$max" '$2 == m' "$tmp/glibc" | sort -u)"
fi
say "glibc: highest symbol version GLIBC_$max (baseline 2.35)"

# 5. The deb's Depends hold tauri.linux.conf.json's depends.
split_deps() { printf '%s\n' "$1" | tr ',' '\n' | sed 's/^[[:space:]]*//; s/[[:space:]]*$//' | grep -v '^$' | LC_ALL=C sort -u; }
dpkg-deb -I "$deb" >"$tmp/info"
actual="$(sed -n 's/^ Depends: //p' "$tmp/info")"
missing="$(LC_ALL=C comm -23 <(split_deps "$deb_depends") <(split_deps "$actual"))"
[ -z "$missing" ] || fail "the deb's Depends \"$actual\" lacks: $missing"
say "deb Depends: $actual"

# 6. Identity: the mode's product name and the expected version.
for f in "$appimage" "$deb"; do
  case "$(basename "$f")" in
    "${product}_${version}_"*) ;;
    *) fail "$(basename "$f") does not start with \"${product}_${version}_\" ($mode)" ;;
  esac
done
say "identity: both names start with \"${product}_${version}_\""

# 7. The update-test endpoint is in no binary but an update-test one.
bins="$(dpkg-deb -c "$deb" | sed -n 's|.* \(\./\)\{0,1\}usr/bin/\([^/][^/]*\)$|\2|p')"
[ -n "$bins" ] && [ "$(printf '%s\n' "$bins" | wc -l)" -eq 1 ] ||
  fail "expected exactly one usr/bin entry in the deb, found: ${bins:-none}"
[ -f "$A/usr/bin/$bins" ] || fail "the AppImage has no usr/bin/$bins"
if [ "$update_test" = 1 ]; then
  say "test endpoint: not checked (--update-test)"
else
  for f in "$A/usr/bin/$bins" "$D/usr/bin/$bins"; do
    strings "$f" >"$tmp/strings"
    if grep -qF '127.0.0.1:8765' "$tmp/strings"; then
      fail "${f#"$tmp"/} carries the update-test endpoint 127.0.0.1:8765"
    fi
  done
  say "test endpoint: 127.0.0.1:8765 in neither usr/bin/$bins"
fi

# 8. Nothing pruned that is needed: no name provided before the repack and
# gone after it is a DT_NEEDED of a remaining ELF (libwayland-* excepted).
before="$listings/appdir-before-$mode-$arch.txt"
after="$listings/appdir-after-$mode-$arch.txt"
[ -f "$before" ] && [ -f "$after" ] || fail "no $before or $after (linux.sh writes them)"
: >"$tmp/needed"
while IFS= read -r f; do
  objdump -p "$f" >"$tmp/p" 2>/dev/null || true
  sed -n 's/^[[:space:]]*NEEDED[[:space:]]*//p' "$tmp/p" >>"$tmp/needed"
done <"$tmp/elfs-appimage"
LC_ALL=C sort -u -o "$tmp/needed" "$tmp/needed"
# The names a listing line provides: its file name and its SONAME.
names() { awk -F '\t' '{ n = $1; sub(/.*\//, "", n); print n; if ($2 != "") print $2 }' | LC_ALL=C sort -u; }
LC_ALL=C comm -23 <(cut -f 1 "$before" | LC_ALL=C sort) <(cut -f 1 "$after" | LC_ALL=C sort) >"$tmp/gone"
awk -F '\t' 'NR == FNR { g[$1]; next } ($1 in g)' "$tmp/gone" "$before" | names >"$tmp/gone-names"
names <"$after" >"$tmp/after-names"
LC_ALL=C comm -23 "$tmp/gone-names" "$tmp/after-names" | LC_ALL=C comm -12 - "$tmp/needed" |
  { grep -v '^libwayland-' || true; } >"$tmp/lost"
[ ! -s "$tmp/lost" ] || fail "the repack pruned libraries a remaining ELF still needs:
$(cat "$tmp/lost")"
say "repack pruned $(wc -l <"$tmp/gone") file(s); none is needed by a remaining ELF"

# 9. No orphan: every *.so* file outside the dlopen module dirs is a DT_NEEDED
# (by SONAME, or file name without one) of some AppDir ELF.
# kept: deployed for a library linuxdeploy then leaves to the host; STOP L1 (h), 2026-12-28
kept_orphans=(libXau.so.6 libXdmcp.so.6 libgraphite2.so.3 libxcb-randr.so.0)
exempt() {
  local name
  for name in "${kept_orphans[@]}"; do
    [ "$1" != "usr/lib/$name" ] || return 0
  done
  case "$1" in
    usr/lib/gstreamer-1.0/* | usr/lib/*/gstreamer1.0/* | \
      usr/lib/gtk-3.0/*/immodules/* | usr/lib/gtk-3.0/*/printbackends/* | usr/lib/gtk-3.0/*/modules/* | \
      usr/lib/gdk-pixbuf-2.0/*/loaders/* | usr/lib/*/gio/modules/* | \
      usr/lib/*/webkit2gtk-4.1/injected-bundle/*) return 0 ;;
  esac
  return 1
}
orphans="$listings/orphans-$mode-$arch.txt"
: >"$orphans"
while IFS=$'\t' read -r path soname; do
  [ -f "$A/$path" ] && [ ! -L "$A/$path" ] || continue
  exempt "$path" && continue
  name="${soname:-${path##*/}}"
  grep -qxF -- "$name" "$tmp/needed" || printf '%s\t%s\n' "$path" "$name" >>"$orphans"
done <"$after"
if [ -s "$orphans" ]; then
  while IFS=$'\t' read -r path name; do say "orphan: $path ($name)"; done <"$orphans"
  [ "$ORPHANS_FAIL" = 0 ] || fail "$(wc -l <"$orphans") orphan librar(y/ies), listed in $orphans"
  say "orphans: $(wc -l <"$orphans") (report-only, ORPHANS_FAIL=0), listed in $orphans"
else
  say "orphans: none ($orphans)"
fi

# 10. usr/lib allow-list (per arch, committed).
# TODO(later): also fail when a listed file is missing from the AppDir (two-way
# compare). See docs/LATER.md, "Linux plan — Phase 2 notes".
listing="$listings/appdir-usrlib-$mode-$arch.txt"
[ -f "$listing" ] || fail "no $listing (linux.sh writes it)"
if [ "$write_allowlist" = 1 ]; then
  LC_ALL=C sort "$listing" >"$allowlist"
  say "allow-list written: $allowlist ($(wc -l <"$allowlist") entries)"
fi
[ -f "$allowlist" ] || fail "no allow-list $allowlist (a dev bundle with MEMLORE_WRITE_APPDIR_ALLOWLIST=1 writes it)"
extra="$(LC_ALL=C comm -23 <(LC_ALL=C sort "$listing") <(LC_ALL=C sort "$allowlist"))"
[ -z "$extra" ] || fail "usr/lib files not in $(basename "$allowlist") (STOP: a codec goes to excluded-codecs.txt, a legitimate library into the allow-list, by a human):
$extra"
say "usr/lib allow-list: $(wc -l <"$listing") files, all in $(basename "$allowlist")"

# 11. Input methods: GTK finds the modules of IBus and Fcitx 5 in the AppImage. Its
# cache names them, and it loads them by file name from usr/lib.
im_cache="$A/usr/lib/gtk-3.0/3.0.0/immodules.cache"
[ -f "$im_cache" ] || fail "the AppImage has no ${im_cache#"$A"/}"
for f in im-ibus.so im-fcitx5.so; do
  grep -qF "\"$f\"" "$im_cache" && [ -f "$A/usr/lib/$f" ] ||
    fail "the AppImage has no input module $f, so typing with it is broken (run linux.sh $arch setup)"
done
for f in libibus-1.0.so.5 libFcitx5GClient.so.2; do
  [ -f "$A/usr/lib/$f" ] || fail "the AppImage lacks $f, which an input module needs"
done
say "input methods: im-ibus.so and im-fcitx5.so, registered, with their libraries"

# 12. --release: the openh264 crate only loads Cisco's library at run time: its
# one feature is `libloading`. `source` would compile the codec into the binary.
# Same rule as check_openh264_features in linux.sh. release-linux.sh reads the
# last line.
if [ "$release" = 1 ]; then
  tree="$(cargo tree --locked --manifest-path "$here/../../src-tauri/Cargo.toml" -e features -i openh264-sys2 \
    --target "$arch-unknown-linux-gnu")" || fail "cargo tree -i openh264-sys2 failed"
  features="$(sed -n 's/.*openh264-sys2 feature "\([^"]*\)".*/\1/p' <<<"$tree" | sort -u)"
  [ "$features" = libloading ] ||
    fail "openh264-sys2 must have only the feature libloading, found: ${features:-none}"
  say "--release: openh264-sys2 has only the feature libloading"
fi
say "all bundle guards passed ($mode $arch)"
