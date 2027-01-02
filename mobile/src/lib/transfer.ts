import type { ExportResult, ImportResult, MemloreErrorCode } from '@/modules/memlore-core';
import type { TKey } from '@/src/i18n';

/** What one job makes: an export, an import, or a recovery sheet. */
export type TransferKind = 'export' | 'import' | 'sheet';

/** What the screen tells of a finished export. */
export type ExportCounts = Pick<ExportResult, 'bytes' | 'entries' | 'attachments' | 'missing'>;

export interface ResultText {
  key: TKey;
  vars?: { count: number };
}

/** What a result says: `texts` starts with its headline. */
export interface ResultTexts {
  /** False as soon as anything is missing, unread or left for another run. */
  complete: boolean;
  texts: ResultText[];
}

/**
 * One job from its start to what it left behind. `job` tells its own ending
 * from that of an older job. `stopping`: the user stopped it and it has not
 * ended yet (a download can take minutes).
 */
export type TransferState =
  | { status: 'idle' }
  /** Started, nothing to count yet: a picker is open, or the password is being checked. */
  | { status: 'preparing'; kind: TransferKind; job: number; stopping: boolean }
  | {
      status: 'running';
      kind: TransferKind;
      job: number;
      stopping: boolean;
      phase: string;
      done: number;
      total: number;
    }
  /** A staged file waits for a share, a preview or its deletion. */
  | ({ status: 'ready'; kind: 'export'; token: string; result: ExportCounts } & ResultTexts)
  | { status: 'ready'; kind: 'sheet'; token: string }
  /** `stoppedByUser`: not by iOS, which ends an import in the background. */
  | ({
      status: 'done';
      kind: 'import';
      result: ImportResult;
      stoppedByUser: boolean;
    } & ResultTexts)
  | { status: 'failed'; kind: TransferKind; code: MemloreErrorCode };

/** How a job ended. */
export type TransferEnd =
  | { type: 'exported'; job: number; token: string; result: ExportCounts }
  | { type: 'sheet_made'; job: number; token: string }
  | { type: 'imported'; job: number; result: ImportResult }
  | { type: 'failed'; job: number; code: MemloreErrorCode };

export type TransferEvent =
  | TransferEnd
  | { type: 'start'; job: number; kind: TransferKind }
  | { type: 'progress'; phase: string; done: number; total: number }
  /** The user stopped the job. */
  | { type: 'stop' }
  /** The staged file is not there any more. */
  | { type: 'file_gone'; token: string }
  /** The user is done with the result or the failure. */
  | { type: 'close' }
  /** The vault locked, or the screen that owned the job is gone. */
  | { type: 'reset' };

export const IDLE: TransferState = { status: 'idle' };

/** The next state; the same object when the event changes nothing. */
export function reduceTransfer(state: TransferState, event: TransferEvent): TransferState {
  const active = state.status === 'preparing' || state.status === 'running' ? state : null;
  switch (event.type) {
    case 'start':
      // Not over a file that is ready either: nothing would delete it.
      if (active || state.status === 'ready') return state;
      return { status: 'preparing', kind: event.kind, job: event.job, stopping: false };
    case 'progress': {
      if (!active || active.stopping) return state;
      const { phase, done, total } = event;
      return { ...active, status: 'running', phase, done, total };
    }
    case 'stop':
      return active && !active.stopping ? { ...active, stopping: true } : state;
    case 'file_gone':
      if (state.status !== 'ready' || state.token !== event.token) return state;
      return { status: 'failed', kind: state.kind, code: 'ERR_NOT_FOUND' };
    case 'close':
      return active ? state : IDLE;
    case 'reset':
      return IDLE;
    default:
      return active && active.job === event.job ? endTransfer(active, event) : state;
  }
}

/**
 * How many entries an unfinished import had added, when `event` leaves nothing
 * on the screen that says so: a lock takes the result of an import the user did
 * not stop, or the result comes after the lock. Else null. Native does not tell
 * of these: for it the import had ended before the lock.
 */
export function untoldImport(state: TransferState, event: TransferEvent): number | null {
  if (event.type === 'reset') {
    const untold = state.status === 'done' && state.result.cancelled && !state.stoppedByUser;
    return untold ? state.result.imported : null;
  }
  if (event.type !== 'imported' || !event.result.cancelled) return null;
  // The state is not that of its job any more: the lock reset it.
  return reduceTransfer(state, event) === state ? event.result.imported : null;
}

function endTransfer(
  active: Extract<TransferState, { job: number }>,
  end: TransferEnd,
): TransferState {
  // A stopped import keeps what it added, so its result shows even then.
  if (end.type === 'imported') {
    const { result } = end;
    const stoppedByUser = active.stopping;
    return { status: 'done', kind: 'import', result, stoppedByUser, ...importTexts(result) };
  }
  if (active.stopping) return IDLE;
  switch (end.type) {
    case 'exported': {
      const { token, result } = end;
      return { status: 'ready', kind: 'export', token, result, ...exportTexts(result) };
    }
    case 'sheet_made':
      return { status: 'ready', kind: 'sheet', token: end.token };
    case 'failed':
      // The picker was closed: nothing to say.
      if (end.code === 'ERR_CANCELLED') return IDLE;
      return { status: 'failed', kind: active.kind, code: end.code };
  }
}

export function exportTexts({ missing }: ExportCounts): ResultTexts {
  const texts: ResultText[] = [{ key: 'mobile.transfer.export_ready' }];
  if (missing > 0) {
    texts.push({ key: 'mobile.transfer.export_incomplete', vars: { count: missing } });
  }
  return { complete: missing === 0, texts };
}

export function importTexts({ imported, problems, cancelled }: ImportResult): ResultTexts {
  const texts: ResultText[] = [
    cancelled
      ? { key: 'mobile.transfer.import_stopped', vars: { count: imported } }
      : { key: 'mobile.transfer.import_done' },
  ];
  if (problems > 0) {
    texts.push({ key: 'mobile.transfer.import_problems', vars: { count: problems } });
  }
  return { complete: !cancelled && problems === 0, texts };
}

/** 0 to 100, or null while there is no total: show a bar without a number. */
export function transferPercent(done: number, total: number): number | null {
  if (!(total > 0) || !Number.isFinite(done / total)) return null;
  return Math.min(100, Math.max(0, Math.floor((done / total) * 100)));
}

// A Record, so a code added to `MemloreErrorCode` and missing here fails the
// typecheck. ERR_CANCELLED and the ERR_LOCKED of a locked vault are never shown.
const ERROR_TEXTS: Record<MemloreErrorCode, TKey> = {
  ERR_LOCKED: 'mobile.error',
  ERR_WRONG_PASSWORD: 'lock.invalid_password',
  ERR_IO: 'mobile.error',
  ERR_FORMAT: 'mobile.transfer.bad_file',
  ERR_BIOMETRIC_DISABLED: 'mobile.error',
  ERR_BIOMETRIC_CANCELLED: 'mobile.error',
  ERR_NOT_FOUND: 'mobile.transfer.file_gone',
  ERR_NAME_TAKEN: 'mobile.error',
  ERR_LAST_JOURNAL: 'mobile.error',
  ERR_SECOND_LOCK_REQUIRED: 'mobile.error',
  ERR_VAULT_NOT_EMPTY: 'mobile.error',
  ERR_WRONG_PHRASE: 'onboard.passphrase_wrong',
  ERR_FOLDER_UNAVAILABLE: 'mobile.media.unavailable',
  ERR_NOT_SYNC_FOLDER: 'mobile.error',
  ERR_CANCELLED: 'mobile.transfer.stopped',
  ERR_NOT_ICLOUD_FOLDER: 'mobile.error',
  ERR_MEDIA_TOO_LARGE: 'mobile.transfer.bad_file',
  ERR_MEDIA_UNAVAILABLE: 'mobile.media.unavailable',
  ERR_MEDIA_NOT_PREVIEWABLE: 'mobile.error',
  ERR_NO_RECOVERY_SLOT: 'mobile.account.no_slot',
  ERR_BOOT_FILE_UNREPAIRABLE: 'mobile.error',
  ERR_SYNC_BUSY: 'mobile.account.sync_busy',
  ERR_ROTATION_PENDING: 'mobile.account.rotation_pending',
  ERR_TRANSFER_CANCELLED: 'mobile.transfer.stopped',
  ERR_NO_SPACE: 'mobile.transfer.no_space',
  ERR_SYNC_INCOMPLETE: 'mobile.transfer.sync_first',
  ERR_TRANSFER_CHANGED: 'mobile.transfer.changed',
  ERR_MIC_DENIED: 'mobile.error',
  ERR_MIC_UNAVAILABLE: 'mobile.error',
  ERR_SPEECH_DENIED: 'mobile.error',
  ERR_SPEECH_UNAVAILABLE: 'mobile.error',
};

export const ERROR_TEXT_CODES = Object.keys(ERROR_TEXTS) as MemloreErrorCode[];

/** Where a code means something else. `read_sheet`: the words of a picked recovery sheet. */
const OWN_ERROR_TEXTS: Record<
  TransferKind | 'read_sheet',
  Partial<Record<MemloreErrorCode, TKey>>
> = {
  // The vault is open: what the lists show changed (a re-lock), and so would the file.
  export: { ERR_LOCKED: 'mobile.transfer.changed' },
  import: { ERR_NOT_FOUND: 'mobile.transfer.journal_gone' },
  // The form counts the words: what is left of ERR_FORMAT is a mistyped one.
  // Preview and share of the page are refused while the screen is recorded or mirrored.
  sheet: {
    ERR_FORMAT: 'onboard.passphrase_wrong',
    ERR_MEDIA_UNAVAILABLE: 'mobile.transfer.sheet_captured',
  },
  read_sheet: {
    ERR_FORMAT: 'mobile.transfer.sheet_import_failed',
    ERR_MEDIA_TOO_LARGE: 'mobile.transfer.sheet_import_failed',
  },
};

/** The text key of a failure. */
export function transferErrorKey(
  kind: TransferKind | 'read_sheet',
  code: MemloreErrorCode,
): TKey {
  return OWN_ERROR_TEXTS[kind][code] ?? ERROR_TEXTS[code];
}
