# shellcheck shell=bash
# Shared VMPal plumbing of linux.sh and smoke-vm.sh. Sourced only, never run.
# The caller defines die() and sets VP_SESSION (the lock holder) before taking
# the lock. No top-level side effect beyond resolving the VMPal CLI.
#
# Registry: /Volumes/Thi2TB/vmpal-build/linux-vms.conf (outside git, shared by
# every project), `role=id` lines: build-arm64, build-amd64, test. VM names and
# ids never go in the repo; they are in the global CLAUDE.md "The VMs".
#
# Lock: ~/.vmpal-locks/linux.lock, one Linux VM at a time across projects.
# `key=value` lines (project, session, started, purpose, vm, and started_vm
# from smoke-vm.sh), created atomically, re-entrant only for the same session,
# released only by its holder, never removed automatically. Held by another
# session: exit 75.

VP_REGISTRY="/Volumes/Thi2TB/vmpal-build/linux-vms.conf"
VP_LOCK="$HOME/.vmpal-locks/linux.lock"
VP_LOCK_TAKEN=0   # 1 once this process created the lock
VP_STARTED_VM=""  # the VM this process started, if any

if command -v vmpal >/dev/null 2>&1; then
  VMPAL=(vmpal)
else
  VMPAL=('/Applications/VMPal.app/Contents/Helpers/VMPalMachine.app/Contents/MacOS/VMPalMachine' --cli)
  [ -x "${VMPAL[0]}" ] || die "VMPal CLI not found (neither vmpal on PATH nor VMPal.app)"
fi

# Prints the id of registry role $1. Strict parser: the file is never sourced.
vp_registry() {
  local role="$1" line n=0 id="" found=0
  [ -f "$VP_REGISTRY" ] || die "no VM registry $VP_REGISTRY"
  while IFS= read -r line || [ -n "$line" ]; do
    n=$((n + 1))
    [[ "$line" =~ ^[a-z0-9-]+=[A-Za-z0-9-]+$ ]] || die "$VP_REGISTRY line $n is not a role=id line"
    if [ "${line%%=*}" = "$role" ]; then
      found=$((found + 1))
      id="${line#*=}"
    fi
  done <"$VP_REGISTRY"
  [ "$found" = 1 ] || die "$VP_REGISTRY has $found '$role=' lines, expected 1"
  printf '%s\n' "$id"
}

# Prints the id of the VM named or identified by $1, empty when there is none.
vp_id() {
  local list
  list="$("${VMPAL[@]}" list --json </dev/null)" || die "vmpal list failed"
  jq -r --arg v "$1" '[.vms[] | select(.id == $v or .name == $v) | .id] | first // ""' <<<"$list"
}

# Prints the state of VM id $1 ("missing" when VMPal has no such VM). Reads
# `list`, which works for a stopped VM (`status` fails on one).
vp_state() {
  local list
  list="$("${VMPAL[@]}" list --json </dev/null)" || die "vmpal list failed"
  jq -r --arg id "$1" '[.vms[] | select(.id == $id) | .state] | first // "missing"' <<<"$list"
}

# Prints why running VM $1 is busy (empty when free): another client holds its
# input or a mask is up. VMPal exposes no count of running exec jobs, so the
# Linux lock is what keeps a second run out.
vp_busy() {
  local status
  status="$("${VMPAL[@]}" status "$1" --json </dev/null)" || die "vmpal status $1 failed"
  jq -r '[
      (if (.controller // "free") != "free" then "controller \(.controller)" else empty end),
      (if (.mask.state // "off") != "off" then "mask \(.mask.state)" else empty end)
    ] | join(", ")' <<<"$status"
}

# Prints "role=id (state)" for every registry VM other than $1 that is not
# stopped (nothing when there is none).
vp_other_linux_running() {
  local line role id state
  [ -f "$VP_REGISTRY" ] || die "no VM registry $VP_REGISTRY"
  while IFS= read -r line || [ -n "$line" ]; do
    [[ "$line" =~ ^[a-z0-9-]+=[A-Za-z0-9-]+$ ]] || die "$VP_REGISTRY has a line that is not role=id"
    role="${line%%=*}"
    id="${line#*=}"
    [ "$id" != "$1" ] || continue
    state="$(vp_state "$id")" || exit 1
    case "$state" in
      stopped | missing) ;;
      *) printf '%s=%s (%s)\n' "$role" "$id" "$state" ;;
    esac
  done <"$VP_REGISTRY"
}

# Prints the lock's value of key $1 (empty when absent).
vp_lock_field() {
  awk -v k="$1" 'index($0, k "=") == 1 { print substr($0, length(k) + 2); exit }' "$VP_LOCK" 2>/dev/null || true
}

# Takes the Linux lock for VP_SESSION (purpose $1, vm $2). Re-entrant for the
# same session; held by another one: prints the holder and exits 75.
vp_lock_acquire() {
  local purpose="$1" vm="$2" age
  [[ "${VP_SESSION:-}" =~ ^[^[:cntrl:]]+$ ]] || die "no lock holder session set (VP_SESSION)"
  # Every field is one line of the lock: a control character would add a line
  # (a forged started_vm= would make unlock stop a VM this session never started).
  [[ "$purpose" =~ ^[^[:cntrl:]]*$ && "$vm" =~ ^[^[:cntrl:]]*$ ]] || die "lock purpose and vm must not contain control characters"
  mkdir -p "${VP_LOCK%/*}"
  if (set -C && printf 'project=Memlore\nsession=%s\nstarted=%s\npurpose=%s\nvm=%s\n' \
    "$VP_SESSION" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$purpose" "$vm" >"$VP_LOCK") 2>/dev/null; then
    VP_LOCK_TAKEN=1
    return 0
  fi
  [ "$(vp_lock_field session)" != "$VP_SESSION" ] || return 0
  {
    echo "error: the Linux lock $VP_LOCK is held by another session:"
    sed 's/^/  /' "$VP_LOCK" 2>/dev/null || true
    age=$(($(date +%s) - $(stat -f %m "$VP_LOCK" 2>/dev/null || date +%s)))
    if [ "$age" -gt 43200 ]; then
      echo "It is $((age / 3600)) h old: tell the user. It is never removed automatically; only its holder or the user removes it."
    else
      echo "Wait until its holder releases it, then run again."
    fi
  } >&2
  exit 75
}

# Releases the Linux lock; refuses when another session holds it.
vp_lock_release() {
  [ -f "$VP_LOCK" ] || return 0
  local holder
  holder="$(vp_lock_field session)"
  [ "$holder" = "$VP_SESSION" ] || die "the Linux lock is held by session '$holder', not '$VP_SESSION'; not released"
  rm -f "$VP_LOCK"
  VP_LOCK_TAKEN=0
}

# Starts VM $1 when it is stopped and records that this process started it.
vp_start_if_stopped() {
  local state
  state="$(vp_state "$1")"
  case "$state" in
    running) ;;
    stopped)
      echo "==> starting VM $1 (this run started it and stops it when done)" >&2
      # Recorded first, so an interrupted or failed start is still stopped.
      VP_STARTED_VM="$1"
      "${VMPAL[@]}" start "$1" </dev/null >/dev/null || die "vmpal start $1 failed"
      ;;
    *) die "VM $1 is $state; wait until it is running or stopped" ;;
  esac
}

# Stops the VM this process started (a normal shutdown, never --force).
vp_stop_if_started() {
  [ -n "$VP_STARTED_VM" ] || return 0
  local id="$VP_STARTED_VM"
  VP_STARTED_VM=""
  "${VMPAL[@]}" stop "$id" </dev/null >/dev/null || { echo "warning: vmpal stop $id failed; stop it by hand (not --force)" >&2; return 1; }
}

# Waits until VM $1 can run commands.
vp_wait_ready() {
  "${VMPAL[@]}" wait "$1" --until ready </dev/null >/dev/null || die "VM $1 did not become ready"
}

# VMPal Tools in VM $1 forward a variable by name (--env NAME, Tools >= 0.35
# on Linux). A dummy variable, never a secret.
vp_tools_ok() {
  local got
  got="$(VP_ENV_PROBE=vmpal-env-probe "${VMPAL[@]}" exec "$1" --env VP_ENV_PROBE -- printenv VP_ENV_PROBE 2>/dev/null)" || return 1
  [ "$got" = vmpal-env-probe ]
}

# EXIT trap: stop the VM this process started, then release the lock if this
# process took it. Never changes the exit status.
vp_cleanup() {
  local rc=$?
  vp_stop_if_started || true
  if [ "$VP_LOCK_TAKEN" = 1 ] && [ "$(vp_lock_field session)" = "$VP_SESSION" ]; then
    rm -f "$VP_LOCK"
    VP_LOCK_TAKEN=0
  fi
  return "$rc"
}
