import type { EntryPage, EntryRow, Journal, SyncStatus } from '@/modules/memlore-core';

/** Rows on one page of the engine's list (`PAGE_SIZE`, memlore-engine `db/paging.rs`). */
export const ENTRY_PAGE_SIZE = 20;

/** The rows loaded so far, without a gap from the newest on, and the whole list's count. */
export interface LoadedRows {
  rows: EntryRow[];
  total: number;
}

/** What a read of the list had behind it when it began. */
export interface ListState {
  /** Changes with each reveal, re-lock, local lock change and choice of a journal. */
  lock: string;
  /** Counts the syncs and imports that changed entries. */
  sync: number;
}

/**
 * What becomes of rows read in `read`, now that it is `now`:
 * - `blank`: they go at once and the list starts again at its first page. One
 *   of them may be hidden now, and this phone knows it;
 * - `reload`: they stay until every loaded page was read again, and go if that fails;
 * - `merge`: they stay, and the first page says what is new.
 * A lock change wins over a sync, whichever came first.
 */
export function rowsSince(read: ListState, now: ListState): 'blank' | 'reload' | 'merge' {
  if (read.lock !== now.lock) return 'blank';
  return read.sync === now.sync ? 'merge' : 'reload';
}

/**
 * Whether a reload that began in `began` goes on now that it is `now`. `reloads`:
 * it reads again, after a sync, rows that are on screen; another sync lets it end
 * (one more follows), as a burst of them would else keep the rows of the last
 * pages from ever being read. A lock change stops every one.
 */
export function readGoesOn(began: ListState, now: ListState, reloads: boolean): boolean {
  const since = rowsSince(began, now);
  return since === 'merge' || (since === 'reload' && reloads);
}

/**
 * Whether changes of a sync that nobody announces are to be signalled at this status.
 * `mayHaveStored`: it got to a step that stores.
 * - Ended: one that failed or was cancelled half way (`idle`) keeps what it stored, maybe
 *   a lock set on another device. `synced` says so itself; so does an `error` end with
 *   per-entry errors that pulled or merged, and the second signal there is one extra reload.
 * - Running: `syncing` again is a stall retry, which does not pull what is stored already,
 *   so it may end `synced` and say nothing. The engine sends `synced` and `error` with
 *   `running` true too: the status that follows with `running` false answers for those.
 */
export function storedUnannounced(
  { phase, running }: Pick<SyncStatus, 'phase' | 'running'>,
  mayHaveStored: boolean,
): boolean {
  return mayHaveStored && (running ? phase === 'syncing' : phase !== 'synced');
}

export interface RowChanges {
  rows: EntryRow[];
  /** Rows that are new or not the object they were. */
  changed: string[];
  /** Ids that were loaded and are not in `rows`. */
  left: string[];
}

export interface EntryListMerge extends RowChanges {
  /** False: something else changed too, and only reading every loaded page again shows it. */
  complete: boolean;
}

/** The engine's order: the newer date first, then the greater id. */
function comesBefore(a: EntryRow, b: EntryRow): boolean {
  return a.entryDate === b.entryDate ? a.id > b.id : a.entryDate > b.entryDate;
}

function sameRow(a: EntryRow, b: EntryRow): boolean {
  return (
    a.id === b.id &&
    a.title === b.title &&
    a.previewText === b.previewText &&
    a.entryDate === b.entryDate &&
    a.emotion === b.emotion &&
    a.isFavorite === b.isFavorite &&
    a.journalId === b.journalId &&
    a.isLocked === b.isLocked &&
    a.isInvisible === b.isInvisible
  );
}

/** `items` appended to `rows` without the ids already there (pages are newest first). */
export function appendRows(rows: readonly EntryRow[], items: readonly EntryRow[]): EntryRow[] {
  const seen = new Set(rows.map((row) => row.id));
  const out = rows.slice();
  for (const row of items) {
    if (seen.has(row.id)) continue;
    seen.add(row.id);
    out.push(row);
  }
  return out;
}

/**
 * The page to read after `rows`. From their count, not from the pages read: after
 * a row left, the page they end in is read again, so the next one skips nothing.
 */
export function nextEntryPage(rows: readonly EntryRow[]): number {
  return Math.floor(rows.length / ENTRY_PAGE_SIZE) + 1;
}

/**
 * `fresh` in place of `old`: an unchanged row keeps its object, and the array is
 * `old` itself when every row does, so what did not change does not draw again.
 * A `touched` row is always the fresh object: its picture may be another one
 * though its texts are not, and a new object is what asks for the picture.
 */
export function reuseRows(
  old: EntryRow[],
  fresh: readonly EntryRow[],
  touched: ReadonlyMap<string, unknown>,
): RowChanges {
  const known = new Map(old.map((row) => [row.id, row]));
  const changed: string[] = [];
  const rows = fresh.map((row) => {
    const was = known.get(row.id);
    known.delete(row.id);
    if (was && !touched.has(row.id) && sameRow(was, row)) return was;
    changed.push(row.id);
    return row;
  });
  const same = rows.length === old.length && rows.every((row, i) => row === old[i]);
  return { rows: same ? old : rows, changed, left: [...known.keys()] };
}

/**
 * The loaded rows after a new read of the first page alone. `touched` are the
 * entries changed since they were loaded, as they are now; null for one that
 * the list does not show any more.
 *
 * The page replaces the part of the list it covers. A touched row goes where
 * its date puts it, and is left out past the last loaded row while more pages
 * exist: its page brings it. Whatever the page or its total shows that neither
 * `touched` nor a page not loaded yet explains makes the result not `complete`.
 */
export function mergeFirstPage(
  { rows: old, total }: LoadedRows,
  page: EntryPage,
  touched: ReadonlyMap<string, EntryRow | null>,
): EntryListMerge {
  const known = new Set(old.map((row) => row.id));
  const paged = new Set(page.items.map((row) => row.id));
  const pageEnd = page.items.at(-1);
  const oldEnd = old.at(-1);
  // Some entries were not loaded: a row past the last loaded one is one of those.
  const partly = old.length < total;
  const unloaded = (row: EntryRow) => partly && (!oldEnd || comesBefore(oldEnd, row));
  const covered = (row: EntryRow) => !page.hasMore || !pageEnd || !comesBefore(pageEnd, row);

  const kept = old.filter((row) => !touched.has(row.id) && !paged.has(row.id) && !covered(row));
  const merged = [...page.items.filter((row) => !touched.has(row.id)), ...kept];
  for (const row of touched.values()) {
    if (row && !(page.hasMore && unloaded(row) && !covered(row))) merged.push(row);
  }
  merged.sort((a, b) => (comesBefore(a, b) ? -1 : 1));

  const unexplained =
    page.items.some((row) => !known.has(row.id) && !touched.has(row.id) && !unloaded(row)) ||
    old.some((row) => !touched.has(row.id) && !paged.has(row.id) && covered(row));
  let least = total;
  let most = total;
  for (const [id, row] of touched) {
    if (known.has(id)) {
      if (row) continue;
      least -= 1;
      most -= 1;
    } else if (row) {
      // New, or back from Trash; or it was counted, on a page not loaded yet.
      most += 1;
    } else {
      least -= 1;
    }
  }
  // With every entry loaded the count is exact.
  const counted =
    partly && page.hasMore
      ? page.total >= least && page.total <= most
      : page.total === merged.length;
  return { ...reuseRows(old, merged, touched), complete: counted && !unexplained };
}

/**
 * Whether every journal of `before` is still listed with the same lock and
 * invisibility. Another device can lock a journal without one of its entries
 * changing, and rows of every loaded page would then have to be covered.
 */
export function sameJournalLocks(before: readonly Journal[], now: readonly Journal[]): boolean {
  const byId = new Map(now.map((journal) => [journal.id, journal]));
  return before.every((journal) => {
    const after = byId.get(journal.id);
    return (
      after !== undefined &&
      after.isLocked === journal.isLocked &&
      after.isInvisible === journal.isInvisible
    );
  });
}
