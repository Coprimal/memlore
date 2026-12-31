# shellcheck shell=bash
# Running x86_64 AppImages inside the amd64 build VM. Sourced only, by
# linux.sh's in-VM scripts and bundle-guards.sh.
#
# A type-2 AppImage carries the marker 41 49 02 at bytes 8-10 of its ELF
# header. The amd64 build VM (Rosetta) refuses to execute such a file ("Exec
# format error"), so there only a copy with these bytes zeroed is executed. A
# shipped AppImage always keeps the marker (bundle-guards.sh asserts it).

# Prints bytes 8-10 of file $1 as "41 49 02".
appimage_marker() { od -An -tx1 -j8 -N3 "$1" | tr -s ' ' | sed 's/^ //; s/ $//'; }

# Zeroes the marker of $1 in place; any other bytes there are left alone. Only
# for build tools and temp copies, never for a bundle.
zero_appimage_marker() {
  [ "$(appimage_marker "$1")" = "41 49 02" ] || return 0
  dd if=/dev/zero of="$1" bs=1 count=3 seek=8 conv=notrunc status=none
}

# Extracts AppImage $1 of arch $2 into ./squashfs-root. $1 is never modified:
# x86_64 runs a zeroed temp copy, deleted afterwards.
extract_appimage() {
  if [ "$2" != x86_64 ]; then
    "$1" --appimage-extract >/dev/null
    return
  fi
  local copy rc=0
  copy="$(mktemp -p .)" || return 1
  { cp "$1" "$copy" && chmod u+x "$copy" && zero_appimage_marker "$copy" && "$copy" --appimage-extract >/dev/null; } || rc=$?
  rm -f "$copy"
  return "$rc"
}
