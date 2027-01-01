import { createContext, type ReactNode, useContext, useEffect, useRef, useState } from 'react';

import MemloreCore, { type Device, type PendingRotation } from '@/modules/memlore-core';
import { errorMessageOf, useSync } from '@/src/hooks/useSync';
import { errorCode, useVault, vaultError, type VaultError } from '@/src/hooks/useVault';

/** What an account call is doing now, for the screen that started it. */
export type AccountWork =
  | 'rotate'
  | 'begin_reset'
  | 'cancel_reset'
  | 'submit_reset'
  | 'revoke'
  | 'resume'
  | 'refresh_devices'
  | 'remove'
  | 'rename';

export type AccountError =
  | VaultError
  /** The device is not on this phone's list (any more). */
  | 'not_found'
  /** The vault locked: the lock screen is up, show nothing. */
  | 'locked'
  /** Another account call is running; this one was not started. */
  | 'busy';

/**
 * How a call ended. After a failure, `rotation` is `pendingRotation` as read
 * after it: `pending` is an unfinished key rotation to resume, `none` that no
 * key change is under way. `unknown` (locked, or the call may still be
 * running): never say that nothing changed.
 */
export type AccountResult<T = void> =
  | { ok: true; value: T }
  | { ok: false; error: AccountError; rotation: 'none' | 'pending' | 'unknown' };

// The engine's time-out message (`run_account_task`), an ERR_IO. Expo wraps
// native messages, so it is matched inside the message, never compared whole.
const TIMED_OUT_MESSAGE = 'took too long';

/**
 * Keys and devices, once for the whole app: mount it inside `SyncProvider` and
 * outside the unlocked guard, so a call that a lock ends still settles here.
 * Components read it through `useAccount()`, never the native module.
 */
export function AccountProvider({ children }: { children: ReactNode }) {
  const account = useAccountState();
  return <AccountContext.Provider value={account}>{children}</AccountContext.Provider>;
}

export type Account = ReturnType<typeof useAccountState>;

const AccountContext = createContext<Account | null>(null);

/** The app-wide account state; only under `AccountProvider`. */
export function useAccount(): Account {
  const account = useContext(AccountContext);
  if (account === null) throw new Error('useAccount() needs an AccountProvider above it');
  return account;
}

/**
 * The provider's state. One account call at a time (`working`); none of them
 * rejects. Passwords, phrases and the new words of a reset are passed through:
 * never stored, never logged, nor is a device's name or id.
 */
function useAccountState() {
  const vault = useVault();
  const sync = useSync();
  const unlocked = vault.status === 'unlocked';
  // The live vault status, for calls that settle after a render.
  const unlockedRef = useRef(unlocked);
  unlockedRef.current = unlocked;
  const [working, setWorking] = useState<AccountWork | null>(null);
  // Set synchronously, unlike `working`: a second tap in the same frame.
  const inFlight = useRef(false);
  const [pendingRotation, setPendingRotation] = useState<PendingRotation | null>(null);
  // Null until read, and while locked.
  const [devices, setDevices] = useState<Device[] | null>(null);
  // Bumped by each read, change and lock: an older answer is dropped.
  const latestRotation = useRef(0);
  const latestDevices = useRef(0);
  // A resume that locked the vault, or timed out, may have finished the rotation
  // without its re-pair recheck, which needs the keys of the next unlock.
  const recheckAfterUnlock = useRef(false);
  const rechecking = useRef(false);

  function applyRotation(next: PendingRotation | null) {
    latestRotation.current += 1;
    if (unlockedRef.current) setPendingRotation(next);
  }

  function applyDevices(next: Device[]) {
    latestDevices.current += 1;
    if (unlockedRef.current) setDevices(next);
  }

  /** ERR_LOCKED while shown unlocked: the vault locked natively. */
  function noteLocked() {
    if (unlockedRef.current) vault.markLocked();
  }

  /** Reads `pendingRotation()` again. Never rejects. */
  async function readRotation(): Promise<'none' | 'pending' | 'locked' | 'unknown'> {
    const seq = ++latestRotation.current;
    try {
      // A nil may arrive as undefined.
      const next = (await MemloreCore.pendingRotation()) ?? null;
      if (seq === latestRotation.current) applyRotation(next);
      return next === null ? 'none' : 'pending';
    } catch (e) {
      return errorCode(e) === 'ERR_LOCKED' ? 'locked' : 'unknown';
    }
  }

  /** The devices as this phone last saw them, no network. Never rejects. */
  async function readDevices(): Promise<void> {
    const seq = ++latestDevices.current;
    try {
      const next = await MemloreCore.listDevices();
      if (seq === latestDevices.current) applyDevices(next);
    } catch (e) {
      // Any other failure keeps the last list.
      if (errorCode(e) === 'ERR_LOCKED') noteLocked();
    }
  }

  async function readAfterUnlock(): Promise<void> {
    const rotation = await readRotation();
    if (rotation === 'locked') {
      noteLocked();
      return;
    }
    // Still pending: the next resume does the recheck itself.
    if (rotation === 'pending') recheckAfterUnlock.current = false;
    await recheckIfOwed();
  }

  /**
   * The re-pair recheck that a resume left behind. The engine answers false
   * while a sync runs, and every unlock starts one: it stays owed until it
   * cleared the block or the status shows none, and is tried again when a sync
   * ends. Quiet: a failure here is not the user's.
   */
  async function recheckIfOwed(): Promise<void> {
    if (!recheckAfterUnlock.current || rechecking.current || !unlockedRef.current) return;
    rechecking.current = true;
    try {
      if (await MemloreCore.recheckRePair()) {
        recheckAfterUnlock.current = false;
        await sync.refresh();
        return;
      }
      const status = await MemloreCore.syncStatus();
      const settled = !status.running && status.blocked?.kind !== 'needs_re_pair';
      if (settled) recheckAfterUnlock.current = false;
    } catch (e) {
      if (errorCode(e) === 'ERR_LOCKED') noteLocked();
    } finally {
      rechecking.current = false;
    }
  }

  // Every answer of the recheck but "cleared" can be a running sync's.
  const syncRunning = sync.status?.running === true;
  useEffect(() => {
    if (unlocked && !syncRunning) void recheckIfOwed();
  }, [unlocked, syncRunning]);

  useEffect(() => {
    if (unlocked) {
      void readAfterUnlock();
      return;
    }
    latestRotation.current += 1;
    latestDevices.current += 1;
    setPendingRotation(null);
    setDevices(null);
  }, [unlocked]);

  // A call that timed out can leave its rotation behind later than the read
  // after it: the sync status then says so.
  const syncWaitsForRotation = sync.status?.blocked?.kind === 'rotation_pending';
  useEffect(() => {
    if (syncWaitsForRotation) void readRotation();
  }, [syncWaitsForRotation]);

  /** Reads again what a failed call may have changed. */
  async function settleFailure(e: unknown): Promise<AccountResult<never>> {
    const code = errorCode(e);
    if (code === 'ERR_LOCKED') {
      noteLocked();
      return { ok: false, error: 'locked', rotation: 'unknown' };
    }
    if (code === 'ERR_IO') {
      // Also a time-out: the call may have got as far as the new keys, which
      // turn Face ID off, or as far as clearing them.
      void vault.refreshBiometric();
      await sync.refresh();
    }
    const rotation = await readRotation();
    if (rotation === 'locked') {
      // A call that ended late cleared the keys, but only a real lock ends the
      // rest of the session. It is dropped while another vault call runs.
      if (!(await vault.lock())) noteLocked();
      return { ok: false, error: 'locked', rotation: 'unknown' };
    }
    // The engine hides a rotation while a call that timed out still works on it.
    const mayStillRun = errorMessageOf(e).includes(TIMED_OUT_MESSAGE);
    return {
      ok: false,
      error: code === 'ERR_NOT_FOUND' ? 'not_found' : vaultError(code),
      rotation: rotation === 'none' && mayStillRun ? 'unknown' : rotation,
    };
  }

  /** Runs one account call; one made while another runs is not started. */
  async function run<T>(work: AccountWork, action: () => Promise<T>): Promise<AccountResult<T>> {
    if (inFlight.current) return { ok: false, error: 'busy', rotation: 'unknown' };
    inFlight.current = true;
    setWorking(work);
    try {
      return { ok: true, value: await action() };
    } catch (e) {
      return await settleFailure(e);
    } finally {
      inFlight.current = false;
      setWorking(null);
    }
  }

  /** The vault has its new keys: nothing is pending, and Face ID may have gone off. */
  function rotationFinished() {
    applyRotation(null);
    void vault.refreshBiometric();
    void sync.refresh();
  }

  /** New keys for the vault; `phrase` is the recovery phrase and stays the same. */
  const rotate = (password: string, phrase: string) =>
    run('rotate', async () => {
      await MemloreCore.rotateKeys(password, phrase);
      rotationFinished();
    });

  /**
   * The 24 new words to write down, for the caller alone: they are not kept
   * here. Nothing changes until `submitReset`; the same words come back until
   * then or until `cancelReset`, also after a lock.
   */
  const beginReset = (password: string) =>
    run('begin_reset', () => MemloreCore.beginPhraseReset(password));

  /** Forgets the new words; the current phrase stays the valid one. Also while locked. */
  const cancelReset = () => run('cancel_reset', () => MemloreCore.cancelPhraseReset());

  /** New keys, and the words of `beginReset` become the recovery phrase. */
  const submitReset = (password: string) =>
    run('submit_reset', async () => {
      await MemloreCore.resetRecoveryPhrase(password);
      rotationFinished();
    });

  /** Cuts a device off with new keys; `phrase` is the recovery phrase and stays the same. */
  const revoke = (deviceId: string, password: string, phrase: string) =>
    run('revoke', async () => {
      await MemloreCore.revokeDevice(deviceId, password, phrase);
      rotationFinished();
      // The local list, which shows the device as revoked: a refresh drops it.
      await readDevices();
    });

  /**
   * Finishes `pendingRotation`; `phrase` only for a revoke. The value is false
   * when there was none. `locked` can also mean that it is finished: the vault
   * then needs the password again, and nothing is pending after that.
   */
  const resume = (password: string, phrase?: string) =>
    run('resume', async () => {
      let resumed: boolean;
      try {
        resumed = await MemloreCore.resumeRotation(password, phrase ?? null);
      } catch (e) {
        // ERR_IO: a time-out can end the same way later.
        const code = errorCode(e);
        if (code === 'ERR_LOCKED' || code === 'ERR_IO') recheckAfterUnlock.current = true;
        throw e;
      }
      rotationFinished();
      await readDevices();
      return resumed;
    });

  /**
   * The local list at once, then the cloud's. It ends a running sync: when the
   * devices screen opens and on a pull, never on a render. A failure keeps the
   * local list.
   */
  function refreshDevices(): Promise<AccountResult> {
    // Outside `run`: the list shows even while another account call runs.
    void readDevices();
    return run('refresh_devices', async () => {
      applyDevices(await MemloreCore.refreshDevices());
    });
  }

  /** Takes a device off the list; it keeps its access (`revoke` cuts it off). */
  const remove = (deviceId: string) =>
    run('remove', async () => {
      await MemloreCore.removeDevice(deviceId);
      await readDevices();
    });

  /** Names this phone; the other devices see it after the next sync. */
  const rename = (name: string) =>
    run('rename', async () => {
      await MemloreCore.renameThisDevice(name);
      await readDevices();
    });

  return {
    /** The account call that runs now, or null. */
    working,
    /**
     * The key rotation to finish with `resume`, or null (also while locked).
     * A new object on each read: depend on whether it is null, not on it.
     */
    pendingRotation,
    /** Null until `refreshDevices` was called once since the unlock. */
    devices,
    rotate,
    beginReset,
    cancelReset,
    submitReset,
    revoke,
    resume,
    refreshDevices,
    remove,
    rename,
  };
}
