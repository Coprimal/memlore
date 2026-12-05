#!/usr/bin/env bash
# The only shell path to the Linux test VM (VMPal). A transport, nothing more:
# it copies files and runs commands; it never builds, clones, installs a
# toolchain, runs pnpm, or touches a snapshot.
#
#   bash scripts/linux/smoke-vm.sh cp   [--vm <name>] <src> <dst>
#   bash scripts/linux/smoke-vm.sh exec [--vm <name>] [--admin] [--env NAME]... -- <cmd…>
#
# The VM comes from --vm, else MEMLORE_LINUX_VM. Its name is never written in
# the repo: it is in the global CLAUDE.md "The VMs" list. Shell state does not
# persist between agent Bash calls, so pass it on every call:
#   MEMLORE_LINUX_VM='<name>' bash scripts/linux/smoke-vm.sh exec -- true
#
# cp: exactly one side starts with ':' and is a path in the VM, relative to the
# VM user's home (":Downloads", ":Downloads/memlore-update-test/").
# exec: runs a program, not a shell line; use /bin/sh -c '…' for shell syntax.
# Under --admin (root) "~" is /root: pass absolute paths. Secrets pass only by
# name (--env NAME forwards this Mac's value), never as values in argv.
set -euo pipefail

usage() {
  cat >&2 <<'EOF'
usage: smoke-vm.sh cp   [--vm <name>] <src> <dst>
       smoke-vm.sh exec [--vm <name>] [--admin] [--env NAME]... -- <cmd…>
EOF
  exit 1
}
die() { echo "smoke-vm: $*" >&2; exit 1; }

if command -v vmpal >/dev/null 2>&1; then
  VMPAL=(vmpal)
else
  VMPAL=('/Applications/VMPal.app/Contents/Helpers/VMPalMachine.app/Contents/MacOS/VMPalMachine' --cli)
  [ -x "${VMPAL[0]}" ] || die "VMPal CLI not found (neither vmpal on PATH nor VMPal.app)"
fi

[ $# -ge 1 ] || usage
sub=$1; shift
vm=${MEMLORE_LINUX_VM:-}
admin=0
envs=()

while [ $# -gt 0 ]; do
  case $1 in
    --vm) [ $# -ge 2 ] || usage; vm=$2; shift 2 ;;
    --admin) [ "$sub" = exec ] || usage; admin=1; shift ;;
    --env)
      [ "$sub" = exec ] && [ $# -ge 2 ] || usage
      [[ $2 =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] || die "--env takes a NAME only, never NAME=value"
      envs+=(--env "$2"); shift 2 ;;
    --) shift; break ;;
    -*) usage ;;
    *) break ;;
  esac
done

[ -n "$vm" ] || die "pass --vm or set MEMLORE_LINUX_VM; the name is in the global CLAUDE.md 'The VMs' list"

state_of() {
  "${VMPAL[@]}" list --json | python3 -c '
import json, sys
d = json.load(sys.stdin)
vms = d if isinstance(d, list) else d.get("vms", [])
name = sys.argv[1]
print(next((v.get("state", "") for v in vms if v.get("name") == name or v.get("id") == name), "missing"))
' "$vm"
}

# Start the VM when it is off, and refuse a VM another client is driving.
state=$(state_of)
case $state in
  missing) die "no VMPal VM named '$vm'" ;;
  running) ;;
  *)
    echo "smoke-vm: '$vm' is $state; starting it (this session started it: shut it down when done)" >&2
    "${VMPAL[@]}" start "$vm" --wait >&2 ;;
esac
"${VMPAL[@]}" wait "$vm" --until ready >/dev/null
busy=$("${VMPAL[@]}" status "$vm" --json | python3 -c '
import json, sys
d = json.load(sys.stdin)
why = []
if d.get("controller", "free") != "free":
    why.append("controller " + str(d.get("controller")))
if (d.get("mask") or {}).get("state", "off") != "off":
    why.append("mask " + str(d["mask"].get("state")))
print(", ".join(why))
')
[ -z "$busy" ] || die "'$vm' is busy ($busy); wait, or ask the session that holds it"

case $sub in
  cp)
    [ $# -eq 2 ] || usage
    src=$1 dst=$2
    if [[ $src == :* && $dst != :* ]]; then
      src="$vm:${src#:}"
    elif [[ $dst == :* && $src != :* ]]; then
      dst="$vm:${dst#:}"
    else
      die "cp: exactly one side must start with ':' (the VM side)"
    fi
    exec "${VMPAL[@]}" cp "$src" "$dst"
    ;;
  exec)
    [ $# -ge 1 ] || usage
    opts=()
    [ "$admin" = 1 ] && opts+=(--admin)
    exec "${VMPAL[@]}" exec "$vm" "${opts[@]+"${opts[@]}"}" "${envs[@]+"${envs[@]}"}" -- "$@"
    ;;
  *) usage ;;
esac
