#!/usr/bin/env bash
# The only shell path to the Linux test VM (VMPal). A transport, nothing more:
# it copies files and runs commands; it never builds, clones, installs a
# toolchain, runs pnpm, or touches a snapshot.
#
#   bash scripts/linux/smoke-vm.sh lock --purpose <text>
#   bash scripts/linux/smoke-vm.sh cp   [--vm <name>] <src> <dst>
#   bash scripts/linux/smoke-vm.sh exec [--vm <name>] [--admin] [--env NAME]... -- <cmd…>
#   bash scripts/linux/smoke-vm.sh unlock
#
# Every call needs MEMLORE_VMPAL_SESSION, the holder of the shared Linux lock
# ~/.vmpal-locks/linux.lock (scripts/linux/vmpal-common.sh). `lock` takes it
# (exit 75 when another session holds it); cp and exec run only while this
# session holds it, and never while a Linux build VM runs. A VM that cp or exec
# starts is recorded in the lock (started_vm=); `unlock` stops each one still
# running, then removes the lock.
#
# The VM comes from --vm, else MEMLORE_LINUX_VM. Its name is never written in
# the repo: it is in the global CLAUDE.md "The VMs" list. Shell state does not
# persist between agent Bash calls, so pass both on every call:
#   MEMLORE_VMPAL_SESSION=<session> MEMLORE_LINUX_VM='<name>' bash scripts/linux/smoke-vm.sh exec -- true
#
# cp: exactly one side starts with ':' and is a path in the VM, relative to the
# VM user's home (":Downloads", ":Downloads/memlore-update-test/").
# exec: runs a program, not a shell line; use /bin/sh -c '…' for shell syntax.
# Under --admin (root) "~" is /root: pass absolute paths. Secrets pass only by
# name (--env NAME forwards this Mac's value), never as values in argv.
set -euo pipefail

usage() {
  cat >&2 <<'EOF'
usage: smoke-vm.sh lock --purpose <text>
       smoke-vm.sh cp   [--vm <name>] <src> <dst>
       smoke-vm.sh exec [--vm <name>] [--admin] [--env NAME]... -- <cmd…>
       smoke-vm.sh unlock
EOF
  exit 1
}
die() { echo "smoke-vm: $*" >&2; exit 1; }

# shellcheck source=scripts/linux/vmpal-common.sh
source "$(dirname "${BASH_SOURCE[0]}")/vmpal-common.sh"

[ $# -ge 1 ] || usage
sub=$1; shift
vm=${MEMLORE_LINUX_VM:-}
admin=0
envs=()
purpose=""

# --- every argument is validated before any VM starts -------------------------
case $sub in
  lock)
    [ $# -eq 2 ] && [ "$1" = --purpose ] && [ -n "$2" ] || usage
    purpose=$2; set --
    ;;
  unlock) [ $# -eq 0 ] || usage ;;
  cp | exec)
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
    if [ "$sub" = cp ]; then
      [ $# -eq 2 ] || usage
      src=$1 dst=$2
      if [[ $src == :* && $dst != :* ]]; then
        src="$vm:${src#:}"
      elif [[ $dst == :* && $src != :* ]]; then
        dst="$vm:${dst#:}"
      else
        die "cp: exactly one side must start with ':' (the VM side)"
      fi
    else
      [ $# -ge 1 ] || usage
    fi
    ;;
  *) usage ;;
esac

VP_SESSION=${MEMLORE_VMPAL_SESSION:-}
[[ $VP_SESSION =~ ^[^[:cntrl:]]+$ ]] ||
  die "set MEMLORE_VMPAL_SESSION (this session's lock holder name) on every call"

case $sub in
  lock)
    vp_lock_acquire "$purpose" "$vm"
    if [ "$VP_LOCK_TAKEN" = 1 ]; then
      echo "smoke-vm: Linux lock taken by session '$VP_SESSION'" >&2
    else
      echo "smoke-vm: Linux lock already held by session '$VP_SESSION'" >&2
    fi
    exit 0
    ;;
  unlock)
    [ -f "$VP_LOCK" ] || die "no Linux lock to release"
    holder=$(vp_lock_field session)
    [ "$holder" = "$VP_SESSION" ] || die "the Linux lock is held by session '$holder', not '$VP_SESSION'; not released"
    while IFS= read -r id; do
      [ -n "$id" ] || continue
      if [ "$(vp_state "$id")" = running ]; then
        echo "smoke-vm: stopping VM $id (this session started it)" >&2
        "${VMPAL[@]}" stop "$id" </dev/null >&2 || die "vmpal stop $id failed; the lock stays; stop it by hand (not --force), then unlock again"
      fi
    done < <(sed -n 's/^started_vm=//p' "$VP_LOCK")
    vp_lock_release
    echo "smoke-vm: Linux lock released" >&2
    exit 0
    ;;
esac

# --- cp / exec: lock, then no build VM, then the VM itself -------------------
[ -f "$VP_LOCK" ] && [ "$(vp_lock_field session)" = "$VP_SESSION" ] ||
  die "session '$VP_SESSION' does not hold the Linux lock; run: smoke-vm.sh lock --purpose <text>"
vm_id=$(vp_id "$vm")
[ -n "$vm_id" ] || die "no VMPal VM named '$vm'"
others=$(vp_other_linux_running "$vm_id") || exit 1
[ -z "$others" ] || die "another Linux VM is running (stop it first, or wait for its holder): $others"

# Start the VM when it is off, and refuse a VM another client is driving.
state=$(vp_state "$vm_id")
if [ "$state" = stopped ]; then
  printf 'started_vm=%s\n' "$vm_id" >>"$VP_LOCK"
fi
vp_start_if_stopped "$vm_id"
vp_wait_ready "$vm_id"
busy=$(vp_busy "$vm_id")
[ -z "$busy" ] || die "'$vm' is busy ($busy); wait, or ask the session that holds it"

case $sub in
  cp) exec "${VMPAL[@]}" cp "$src" "$dst" ;;
  exec)
    opts=()
    [ "$admin" = 1 ] && opts+=(--admin)
    exec "${VMPAL[@]}" exec "$vm" "${opts[@]+"${opts[@]}"}" "${envs[@]+"${envs[@]}"}" -- "$@"
    ;;
esac
