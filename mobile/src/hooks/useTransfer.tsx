import { createContext, type ReactNode, useContext, useEffect, useRef, useState } from 'react';
import { AppState } from 'react-native';

import MemloreCore, {
  type ExportPreview,
  type ImportSource,
  type MemloreErrorCode,
} from '@/modules/memlore-core';
import { errorCode, useVault } from '@/src/hooks/useVault';
import {
  IDLE,
  reduceTransfer,
  type TransferEnd,
  type TransferEvent,
  type TransferKind,
  type TransferState,
  untoldImport,
} from '@/src/lib/transfer';

/**
 * The export or import of the app, once for all of it: mount it in the root
 * layout, so a job outlives the screen that started it. Components read it
 * through `useTransfer()`, never the native module.
 */
export function TransferProvider({ children }: { children: ReactNode }) {
  const transfer = useTransferState();
  return <TransferContext.Provider value={transfer}>{children}</TransferContext.Provider>;
}

export type Transfer = ReturnType<typeof useTransferState>;

const TransferContext = createContext<Transfer | null>(null);

/** The app-wide export or import; only under `TransferProvider`. */
export function useTransfer(): Transfer {
  const transfer = useContext(TransferContext);
  if (transfer === null) throw new Error('useTransfer() needs a TransferProvider above it');
  return transfer;
}

/** Native deletes the copies by itself at a lock; an unknown token is fine. */
function dropStaged(token: string): void {
  MemloreCore.discardStaged(token).catch(() => {});
}

/**
 * One job at a time and the staged file it leaves: what the export, the import
 * and the recovery sheet (`useRecoverySheet`) share. `open`: the vault is
 * unlocked for this job; once it is not, the state is idle and a late answer is
 * dropped. `onUntoldImport` gets the count of `untoldImport`; it may only use
 * refs and state setters. Nothing here rejects.
 */
export function useTransferJob(open: boolean, onUntoldImport?: (added: number) => void) {
  const vault = useVault();
  // The live value, for calls that settle after a render.
  const openRef = useRef(open);
  openRef.current = open;
  const [state, setState] = useState<TransferState>(IDLE);
  // The same, set synchronously: a second tap or an event before the next render.
  const current = useRef<TransferState>(IDLE);
  const lastJob = useRef(0);
  // The native call of the last job has not settled. It can outlast its state:
  // a lock resets that at once.
  const unsettled = useRef(false);
  // The app went to the background during the job: native deletes its file.
  const leftApp = useRef(false);
  const [sharing, setSharing] = useState(false);
  const sharingNow = useRef(false);

  function dispatch(event: TransferEvent): void {
    const untold = untoldImport(current.current, event);
    if (untold !== null) onUntoldImport?.(untold);
    const next = reduceTransfer(current.current, event);
    if (next === current.current) return;
    current.current = next;
    setState(next);
  }

  useEffect(() => {
    if (!open) dispatch({ type: 'reset' });
  }, [open]);

  useEffect(() => {
    // Not on `inactive`: the share sheet and a picker cause that too.
    const appState = AppState.addEventListener('change', (next) => {
      if (next !== 'background') return;
      leftApp.current = true;
      const now = current.current;
      if (now.status !== 'ready') return;
      dropStaged(now.token);
      dispatch({ type: 'file_gone', token: now.token });
    });
    return () => appState.remove();
  }, []);

  /**
   * The code to show for a failed call, or null when the vault is locked (the
   * lock screen is up then). ERR_LOCKED alone does not say that: an export ends
   * with it too when locked entries are covered again or the invisible vault
   * closes. That one is returned: no lock screen over an open vault.
   */
  async function failureCode(e: unknown): Promise<MemloreErrorCode | null> {
    const code = errorCode(e) ?? 'ERR_IO';
    if (code !== 'ERR_LOCKED') return code;
    try {
      await MemloreCore.autoLockSeconds();
    } catch (probe) {
      if (errorCode(probe) === 'ERR_LOCKED') {
        if (openRef.current) vault.markLocked();
        return null;
      }
    }
    return code;
  }

  /** The job still runs and nobody stopped it. */
  function isWanted(job: number): boolean {
    const now = current.current;
    return (
      (now.status === 'preparing' || now.status === 'running') && now.job === job && !now.stopping
    );
  }

  /**
   * Starts a job at once; false, with nothing changed, while another one is there
   * or the vault is not open.
   */
  function start(kind: TransferKind, work: (job: number) => Promise<TransferEnd>): boolean {
    if (!openRef.current) return false;
    const job = lastJob.current + 1;
    dispatch({ type: 'start', job, kind });
    if (!isWanted(job)) return false;
    lastJob.current = job;
    if (unsettled.current) {
      // One that a lock took from the screen still ends natively.
      dispatch({ type: 'failed', job, code: 'ERR_SYNC_BUSY' });
      return true;
    }
    unsettled.current = true;
    leftApp.current = false;
    void finish(job, work);
    return true;
  }

  async function finish(job: number, work: (job: number) => Promise<TransferEnd>): Promise<void> {
    try {
      const end = await work(job);
      dispatch(end);
      if (!('token' in end)) return;
      const now = current.current;
      // Stopped, locked or left meanwhile: nobody else knows of this file.
      const kept = now.status === 'ready' && now.token === end.token;
      if (kept && !leftApp.current) return;
      dropStaged(end.token);
      dispatch({ type: 'file_gone', token: end.token });
    } catch (e) {
      const code = await failureCode(e);
      // Null: the lock resets the state.
      if (code !== null) dispatch({ type: 'failed', job, code });
    } finally {
      unsettled.current = false;
    }
  }

  /** The failure of a call on the staged file: null is nothing to show. */
  async function fileFailure(token: string, e: unknown): Promise<MemloreErrorCode | null> {
    const code = await failureCode(e);
    if (code === 'ERR_NOT_FOUND') dispatch({ type: 'file_gone', token });
    return code === 'ERR_CANCELLED' ? null : code;
  }

  /**
   * Opens the share sheet for the file that is `ready`, which stays until
   * `discard`. `completed` is false when the user closed it or another one is up.
   */
  async function share(): Promise<{ completed: boolean; error: MemloreErrorCode | null }> {
    const now = current.current;
    if (now.status !== 'ready' || sharingNow.current) return { completed: false, error: null };
    sharingNow.current = true;
    setSharing(true);
    try {
      const { completed } = await MemloreCore.shareStaged(now.token);
      return { completed, error: null };
    } catch (e) {
      return { completed: false, error: await fileFailure(now.token, e) };
    } finally {
      sharingNow.current = false;
      setSharing(false);
    }
  }

  /** Shows the file that is `ready`; resolves the failure's code, or null. */
  async function preview(): Promise<MemloreErrorCode | null> {
    const now = current.current;
    if (now.status !== 'ready') return null;
    try {
      await MemloreCore.previewStaged(now.token);
      return null;
    } catch (e) {
      return await fileFailure(now.token, e);
    }
  }

  /** Back to idle from a result or a failure; the staged file is deleted. Not while a job runs. */
  function discard(): void {
    const now = current.current;
    if (now.status === 'ready') dropStaged(now.token);
    dispatch({ type: 'close' });
  }

  /** The owner is gone: the file goes too, and a job that still runs is dropped at its end. */
  function abandon(): void {
    discard();
    dispatch({ type: 'reset' });
  }

  return {
    state,
    current,
    dispatch,
    failureCode,
    isWanted,
    start,
    sharing,
    share,
    preview,
    discard,
    abandon,
  };
}

/** The provider's state. The password is passed through: never stored, never logged. */
function useTransferState() {
  const { status } = useVault();
  const unlocked = status === 'unlocked';
  const unlockedRef = useRef(unlocked);
  unlockedRef.current = unlocked;
  const [interruptedImport, setInterruptedImport] = useState<number | null>(null);
  // A count still to show, until an unlock shows it.
  const untold = useRef<number | null>(null);
  const job = useTransferJob(unlocked, (added) => {
    // Its result can come after that unlock too.
    if (unlockedRef.current) setInterruptedImport(added);
    else untold.current = added;
  });
  // The stop was sent once more, to a job that had not begun at the first one.
  const stopRepeated = useRef(false);

  // After the reset in `useTransferJob`, which fills `untold`.
  useEffect(() => {
    if (!unlocked) {
      setInterruptedImport(null);
      // The vault was deleted: the count goes with it, as in the engine.
      if (status === 'first_launch') untold.current = null;
      return;
    }
    // Native tells it once.
    MemloreCore.lastInterruptedImport()
      // Only a notice: never an error of its own.
      .catch(() => null)
      .then((added) => {
        // A nil may arrive as undefined; 0 is an answer.
        if (typeof added === 'number') untold.current = added;
        // Locked again meanwhile: the next unlock shows it.
        if (!unlockedRef.current || untold.current === null) return;
        setInterruptedImport(untold.current);
        untold.current = null;
      });
  }, [status]);

  useEffect(() => {
    const progress = MemloreCore.addListener('onTransferProgress', ({ phase, done, total }) => {
      const now = job.current.current;
      const stopping = (now.status === 'preparing' || now.status === 'running') && now.stopping;
      // Native ignores a stop until the job itself runs (an export checks the password first).
      if (stopping && !stopRepeated.current) {
        stopRepeated.current = true;
        MemloreCore.cancelTransfer().catch(() => {});
      }
      job.dispatch({ type: 'progress', phase, done, total });
    });
    return () => progress.remove();
  }, []);

  /** What an export would hold now: ask when its screen opens, and after a reveal or re-lock. */
  async function exportPreview(): Promise<
    { preview: ExportPreview } | { error: MemloreErrorCode | null }
  > {
    try {
      const preview = await MemloreCore.exportPreview();
      // A nil may arrive as undefined.
      return { preview: { ...preview, lockedLeftOut: preview.lockedLeftOut ?? null } };
    } catch (e) {
      return { error: await job.failureCode(e) };
    }
  }

  /**
   * Exports what the lists show readably now: `ready` with the file, or `failed`
   * (ERR_WRONG_PASSWORD too). False when another job or its file is there, or
   * the vault is not open.
   */
  function startExport(password: string, fetchMissing: boolean): boolean {
    return job.start('export', async (id) => {
      const { token, bytes, entries, attachments, missing } = await MemloreCore.exportVault(
        password,
        fetchMissing,
      );
      const result = { bytes, entries, attachments, missing };
      return { type: 'exported', job: id, token, result };
    });
  }

  /**
   * Opens the picker for `source`, then imports what was picked into `journalId`
   * (null: the first journal; ignored for `memlore`): `done`, `failed`, or idle
   * when the picker was closed. Call it when no sheet or alert is on screen any
   * more. False when another job or its file is there, or the vault is not open.
   */
  function startImport(source: ImportSource, journalId: string | null): boolean {
    return job.start('import', async (id) => {
      const { token } = await MemloreCore.pickImport(source);
      try {
        // Stopped or locked while the picker was up.
        if (!job.isWanted(id)) return { type: 'failed', job: id, code: 'ERR_TRANSFER_CANCELLED' };
        const result = await MemloreCore.importArchive(token, journalId);
        return { type: 'imported', job: id, result };
      } finally {
        dropStaged(token);
      }
    });
  }

  /**
   * Stops the running job: `stopping` at once, then idle, or `done` with what an
   * import had added. A download can keep it for minutes.
   */
  function cancel(): void {
    const now = job.current.current;
    if (now.status !== 'preparing' && now.status !== 'running') return;
    if (now.stopping) return;
    stopRepeated.current = false;
    job.dispatch({ type: 'stop' });
    MemloreCore.cancelTransfer().catch(() => {});
  }

  return {
    state: job.state,
    exportPreview,
    startExport,
    startImport,
    cancel,
    /** The share sheet is up, or on its way. */
    sharing: job.sharing,
    share: job.share,
    discard: job.discard,
    /**
     * How many entries the last import had added (0 included) when a lock ended
     * it, or when iOS did and a lock took its result from the screen. Until
     * `dismissInterruptedImport`, a lock or the app's end.
     */
    interruptedImport,
    dismissInterruptedImport: () => setInterruptedImport(null),
  };
}
