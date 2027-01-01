import { useFocusEffect } from 'expo-router';
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from 'react';

import MemloreCore, {
  type Emotion,
  type EntryDetail,
  type EntryRow,
  type Journal,
  type MemloreErrorCode,
  type Tag,
} from '@/modules/memlore-core';
import { recheckEntryThumbs } from '@/src/hooks/useEntryThumbs';
import { useLockSession } from '@/src/hooks/useLockSession';
import { errorCode, useVault } from '@/src/hooks/useVault';
import {
  appendRows,
  ENTRY_PAGE_SIZE,
  type ListState,
  mergeFirstPage,
  nextEntryPage,
  readGoesOn,
  reuseRows,
  type RowChanges,
  rowsSince,
  sameJournalLocks,
} from '@/src/lib/entryListMerge';
import { flushAll } from '@/src/lib/flushRegistry';
import { dropCachedRows, getCachedRow, putCachedRow, removeCachedRow } from '@/src/lib/rowCache';

// The row cache lives in its own module so useVault can clear it on every lock
// without importing this file.
export { getCachedRow, putCachedRow, removeCachedRow } from '@/src/lib/rowCache';

// Two signals, never mixed. `listsDirty`: bumped by every lock or invisibility
// change of an entry or journal on this phone (and every move): rows read before
// it may show an entry now locked as plain, so lists drop them at once.
// `listsStale`: bumped when a sync or an import changed entries (or a sync failed or
// was cancelled when it may have): the Entries list keeps its rows until it has read them again,
// which it does at once, also under another screen. That may bring a lock set on
// another device, so they never outlive that read, nor its failure.
let listsDirty = 0;
let listsStale = 0;
const dirtyListeners = new Set<() => void>();

function subscribeDirty(listener: () => void): () => void {
  dirtyListeners.add(listener);
  return () => dirtyListeners.delete(listener);
}

const readDirty = () => listsDirty;
const readStale = () => listsStale;
const readBoth = () => listsDirty + listsStale;

/** An entry or journal lock changed: every entry list reads again (empty until then). */
export function markEntryListsDirty(): void {
  listsDirty += 1;
  for (const listener of dirtyListeners) listener();
}

/**
 * A sync or an import changed entries, or may have (`useSync`'s listeners alone
 * call this): every list reads again, the Entries list with its rows on screen.
 * Never for a lock change made on this phone.
 */
export function markEntryListsStale(): void {
  listsStale += 1;
  for (const listener of dirtyListeners) listener();
}

/**
 * Changes with each `markEntryListsDirty` and `markEntryListsStale`: a list read
 * before either must not be shown, or has to be read again.
 */
export function useEntryListsDirty(): number {
  return useSyncExternalStore(subscribeDirty, readBoth, readBoth);
}

/** Changes with `markEntryListsDirty` alone: what may be hidden now must go at once. */
export function useEntryListsLocked(): number {
  return useSyncExternalStore(subscribeDirty, readDirty, readDirty);
}

/** In place of an id: any entry may have changed. */
const EVERY_ENTRY = '*';
/** More touched entries than this are not read one by one: the loaded pages are. */
const TOUCHED_MAX = 20;
/** The most pages one `loadMore()` reads. */
const MORE_PAGES = 5;
/** How many pages a reload of every loaded page asks for at a time. */
const PAGES_AT_ONCE = 5;

// The entries changed on this phone since the list last read them, by id, with
// the mark's number: a read clears only the marks it began with.
const touched = new Map<string, number>();
let touchCount = 0;

/**
 * These entries may have changed: the list reads them again on its next read,
 * besides its first page. A lock or invisibility change also needs
 * `markEntryListsDirty`.
 */
export function markEntriesTouched(ids: readonly string[]): void {
  touchCount += 1;
  for (const id of ids) touched.set(id, touchCount);
}

/** The list's row of an entry read whole (its text and tags stay out of the lists). */
function rowOf(entry: EntryDetail): EntryRow {
  return {
    id: entry.id,
    title: entry.title,
    previewText: entry.previewText,
    entryDate: entry.entryDate,
    emotion: entry.emotion,
    isFavorite: entry.isFavorite,
    journalId: entry.journalId,
    isLocked: entry.isLocked,
    isInvisible: entry.isInvisible,
  };
}

/**
 * Each entry's row as it is now; null when `journalId`'s list does not show it.
 * Rejects when one is refused (covered now, or the read failed).
 */
async function readTouched(
  ids: readonly string[],
  journalId: string | null,
): Promise<Map<string, EntryRow | null>> {
  const rows = await Promise.all(
    ids.map(async (id) => {
      try {
        const row = rowOf(await MemloreCore.getEntry(id));
        return journalId === null || row.journalId === journalId ? row : null;
      } catch (e) {
        if (errorCode(e) !== 'ERR_NOT_FOUND') throw e;
        removeCachedRow(id);
        return null;
      }
    }),
  );
  return new Map(ids.map((id, i) => [id, rows[i]]));
}

/** Returned in place of rows read before the last lock change. */
const NO_ROWS: EntryRow[] = [];
/** For a merge of pages that are all read again. */
const NONE_TOUCHED: ReadonlyMap<string, EntryRow | null> = new Map();

/** `ListState.lock`; the journal counts too: another journal's rows and total are as stale. */
const lockOf = (generation: number, dirty: number, journalId: string | null) =>
  `${generation}:${dirty}:${journalId ?? ''}`;

/**
 * The entry list, newest first: every listed journal, or only `journalId`.
 * Loads page 1 on focus and up to `MORE_PAGES` more with each `loadMore()` (for
 * `onEndReached`). A later focus reads page 1 and the entries touched since
 * (`markEntriesTouched`) and merges them into the rows, which keep their
 * objects where nothing changed; what that does not explain, or a sync that
 * changed entries (`markEntryListsStale`, focused or not), reads every loaded page
 * again, the rows staying meanwhile; they go when that read fails. A change of the lock session's
 * `generation` (a reveal or re-lock) starts again at page 1. Components use
 * this, never the native module. `failure` is the last error's code; a journal-only
 * list refused with ERR_SECOND_LOCK_REQUIRED or ERR_NOT_FOUND (the journal is
 * locked or gone) empties instead of setting `error`.
 *
 * Rows read before the last reveal, re-lock or lock change
 * (`markEntryListsDirty`) are never returned (fail closed): `rows` is empty,
 * `total` null and `loading` true until a read in the current state succeeds,
 * or empty with `error` when it failed. The same goes for rows read for
 * another `journalId`. `view` names that state: it changes with each of them.
 */
export function useEntries(journalId: string | null) {
  const vault = useVault();
  // A new reveal, re-lock or lock change gives `refresh` a new identity, so
  // the focus effect below reloads at once (or on the next focus).
  const { generation: lockGeneration } = useLockSession();
  const dirty = useEntryListsLocked();
  const sync = useSyncExternalStore(subscribeDirty, readStale, readStale);
  const lockState = lockOf(lockGeneration, dirty, journalId);
  // For a read that must say what it ran in.
  const latest = useRef({ lockGeneration, journalId });
  latest.current = { lockGeneration, journalId };
  /** As it is now: a signal counts before the render it causes. */
  const stateOf = (journal: string | null): ListState => ({
    lock: lockOf(latest.current.lockGeneration, listsDirty, journal),
    sync: listsStale,
  });
  // What `rows` and `total` were read in.
  const [readIn, setReadIn] = useState<ListState>(() => ({ lock: lockState, sync }));
  const readInRef = useRef(readIn);
  readInRef.current = readIn;
  const [rows, setRows] = useState<EntryRow[]>([]);
  const [total, setTotal] = useState<number | null>(null);
  const [hasMore, setHasMore] = useState(false);
  // A reload (first load, focus, refresh) is running; `loadingMore` a next page.
  const [loading, setLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState(false);
  // The last failure's module code (null after a success or a non-module error).
  const [failure, setFailure] = useState<MemloreErrorCode | null>(null);
  // What `rows` and `total` say now, for a read that merges into them.
  const shown = useRef<{ rows: EntryRow[]; total: number | null }>({ rows, total });
  // The journals when the rows were read: a lock that another device set shows here first.
  const journalsRead = useRef<Journal[]>([]);
  // Bumped by each reload and on unmount: an older answer is dropped.
  const generation = useRef(0);
  // A reload or a next page is running; `loadMore()` does not start then.
  const inFlight = useRef<'reload' | 'more' | null>(null);
  // The end was reached while a reload ran: the list asks only once for it.
  const moreWanted = useRef(false);
  // What the running reload began in, when a sync asked for it and rows are on screen.
  const reloading = useRef<ListState | null>(null);
  const focused = useRef(false);
  // The focus came while that one ran: it goes on, and what was touched meanwhile is read after it.
  const focusedMeanwhile = useRef(false);
  // Entries on their way to Trash: pages are counted without them already.
  const trashing = useRef(0);
  const creating = useRef(false);

  useEffect(() => {
    return () => {
      generation.current += 1;
    };
  }, []);

  /**
   * Something shown may be locked now though no lock change was announced: every
   * list goes blank at once, and reads again as after one.
   */
  function startAgain() {
    dropCachedRows();
    markEntryListsDirty();
  }

  function put(next: EntryRow[], count: number | null) {
    shown.current = { rows: next, total: count };
    setRows(next);
    setTotal(count);
    setHasMore(count !== null && next.length < count);
  }

  /** `rows` and `total` are the answer for `at`. */
  function settle(at: ListState) {
    readInRef.current = at;
    setReadIn(at);
  }

  /** Whether the lock view, the journal or the entries changed since `at`. */
  const changedSince = (at: ListState) =>
    rowsSince(at, stateOf(latest.current.journalId)) !== 'merge';

  /** Rows of a read that began in `at`; none once a newer sync emptied the cache. */
  function cacheRows(items: readonly EntryRow[], at: ListState) {
    if (at.sync !== listsStale) return;
    for (const row of items) putCachedRow(row);
  }

  /**
   * Shows what a read that began in `at` brought. A picture never outlives a change of its
   * entry's lock.
   */
  function land({ rows: next, changed, left }: RowChanges, count: number, at: ListState) {
    const before = new Map(shown.current.rows.map((row) => [row.id, row]));
    const fresh = new Set(changed);
    for (const id of left) removeCachedRow(id);
    for (const row of next) {
      if (!fresh.has(row.id)) continue;
      const was = before.get(row.id);
      if (was && (was.isLocked !== row.isLocked || was.isInvisible !== row.isInvisible)) {
        removeCachedRow(row.id);
      }
    }
    cacheRows(next.filter((row) => fresh.has(row.id)), at);
    put(next, count);
  }

  /** `at`: what the failed call started in. */
  function fail(e: unknown, at: ListState) {
    const code = errorCode(e);
    if (code === 'ERR_LOCKED') {
      vault.markLocked();
      return;
    }
    setFailure(code);
    if (journalId !== null && (code === 'ERR_SECOND_LOCK_REQUIRED' || code === 'ERR_NOT_FOUND')) {
      // The filtered journal is locked or gone: its rows (maybe read while
      // revealed) are dropped, and the screen falls back to All journals.
      put([], null);
      // An older failure must not show during the fallback.
      setError(false);
      // Empty is this lock state's answer: the screen may fall back now.
      settle(at);
      return;
    }
    setError(true);
  }

  const refresh = useCallback(async () => {
    const gen = ++generation.current;
    const at = stateOf(journalId);
    const since = rowsSince(readInRef.current, at);
    const reloads = since === 'reload' && shown.current.total !== null;
    const now = () => stateOf(latest.current.journalId);
    // A newer read, or a lock change or sync that landed meanwhile: no more of this one is kept
    // (`readGoesOn` says when a sync lets it end).
    const dropped = () => gen !== generation.current || !readGoesOn(at, now(), reloads);
    // Under another screen: the entry open there may still change after its page was read.
    const behind = !focused.current;
    reloading.current = reloads ? at : null;
    focusedMeanwhile.current = false;
    inFlight.current = 'reload';
    setLoading(true);
    const marks = new Map(touched);
    // Every loaded page is read again: what is on screen may be wrong anywhere. Known before
    // the first read, as its failure drops the rows too.
    let whole = since === 'reload' || marks.has(EVERY_ENTRY) || marks.size > TOUCHED_MAX;
    try {
      // The journals first: a lock set between the two is then seen by the next read.
      const [journals, first] = await Promise.all([
        MemloreCore.listJournals(),
        MemloreCore.listEntries(journalId, 1),
      ]);
      if (dropped()) return;
      if (since === 'blank' || shown.current.total === null) {
        // Nothing to keep: the list starts again at the top.
        moreWanted.current = false;
        const changed = first.items.map((row) => row.id);
        land({ rows: first.items, changed, left: [] }, first.total, at);
      } else if (!sameJournalLocks(journalsRead.current, journals)) {
        startAgain();
        return;
      } else {
        if (!whole) {
          let changes: Map<string, EntryRow | null>;
          try {
            changes = await readTouched([...marks.keys()], journalId);
          } catch (e) {
            if (dropped()) return;
            if (errorCode(e) === 'ERR_LOCKED') throw e;
            // Maybe locked now, and its row is still on screen.
            startAgain();
            return;
          }
          if (dropped()) return;
          const { rows: old, total: count } = shown.current;
          const merged = mergeFirstPage({ rows: old, total: count ?? 0 }, first, changes);
          // Shown even when more is wrong: what is gone goes now.
          land(merged, first.total, at);
          whole = !merged.complete;
          if (whole) {
            // Its total hides the mismatch from the next read, should this one be dropped.
            markEntriesTouched([EVERY_ENTRY]);
            marks.set(EVERY_ENTRY, touchCount);
          }
        }
        if (whole) {
          const pages = Math.ceil(shown.current.rows.length / ENTRY_PAGE_SIZE);
          let last = first;
          for (let page = 2; ; page += PAGES_AT_ONCE) {
            // What the pages read so far say is shown at once: one of their rows may be
            // covered now. The rows after them stay until their own page answers.
            const { rows: old, total: count } = shown.current;
            const merged = mergeFirstPage({ rows: old, total: count ?? 0 }, last, NONE_TOUCHED);
            land(merged, last.total, at);
            // Stops early when the list got shorter since those pages were loaded.
            if (page > pages || !last.hasMore) break;
            const next = await Promise.all(
              Array.from({ length: Math.min(PAGES_AT_ONCE, pages - page + 1) }, (_, i) =>
                MemloreCore.listEntries(journalId, page + i),
              ),
            );
            if (dropped()) return;
            const items = next.flatMap((each) => each.items);
            last = { ...next[next.length - 1], items: appendRows(last.items, items) };
          }
          land(reuseRows(shown.current.rows, last.items, marks), last.total, at);
          // Read again just now, each of them: a sync had dropped them all.
          cacheRows(last.items, at);
          recheckEntryThumbs();
        }
      }
      journalsRead.current = journals;
      for (const [id, mark] of marks) {
        if (touched.get(id) === mark && (!behind || id === EVERY_ENTRY)) touched.delete(id);
      }
      settle(at);
      setError(false);
      setFailure(null);
    } catch (e) {
      if (gen !== generation.current) return;
      if (whole) {
        put([], null);
        dropCachedRows();
      }
      fail(e, at);
    } finally {
      if (gen === generation.current) {
        inFlight.current = null;
        reloading.current = null;
        setLoading(false);
        // Once more, however many syncs came meanwhile. A lock change reads again by itself.
        const after = rowsSince(at, now());
        const missed = focusedMeanwhile.current && touched.size > 0;
        if (after === 'reload' || (after === 'merge' && missed)) void refreshRef.current();
      }
    }
  }, [journalId, lockState]);
  // A reload asked for after an await must read the journal shown now, not the
  // one of the render that started the action (its rows would show under the new name).
  const refreshRef = useRef(refresh);
  refreshRef.current = refresh;

  useFocusEffect(
    useCallback(() => {
      focused.current = true;
      // A reload that a sync started under another screen goes on, unless a lock changed.
      const running = reloading.current;
      if (running && rowsSince(running, stateOf(journalId)) !== 'blank') {
        focusedMeanwhile.current = true;
      } else void refresh();
      return () => {
        focused.current = false;
      };
    }, [refresh]),
  );

  // A sync changed entries: read at once, also under another screen, whose way back would else
  // show the old rows first. A reload under way sees it at its end, and a trash ends in one (read
  // before the entry is in Trash, its row would come back); a blank list waits for the focus (above).
  useEffect(() => {
    if (inFlight.current === 'reload' || trashing.current > 0) return;
    if (rowsSince(readInRef.current, stateOf(journalId)) === 'reload') void refreshRef.current();
  }, [sync]);

  const loadMore = useCallback(async () => {
    const at = stateOf(journalId);
    // The rows shown are from an older lock state: only a reload may replace them.
    if (rowsSince(readInRef.current, at) === 'blank') return;
    if (inFlight.current !== null || trashing.current > 0) {
      // Also at the list's end: the reload may bring more.
      if (inFlight.current !== 'more') moreWanted.current = true;
      return;
    }
    if (!hasMore) return;
    const gen = generation.current;
    moreWanted.current = false;
    inFlight.current = 'more';
    setLoadingMore(true);
    try {
      const from = nextEntryPage(shown.current.rows);
      let items: EntryRow[] = [];
      let more = true;
      let count = shown.current.total;
      for (let page = from; page < from + MORE_PAGES && more; page++) {
        const next = await MemloreCore.listEntries(journalId, page);
        // A page from before a lock change or a sync drops them all, and the reload asks anew.
        if (gen !== generation.current || changedSince(at)) {
          moreWanted.current = true;
          return;
        }
        items = appendRows(items, next.items);
        more = next.hasMore;
        // Something changed unannounced: these pages may not continue the rows.
        if (next.total !== count) markEntriesTouched([EVERY_ENTRY]);
        count = next.total;
      }
      for (const row of items) putCachedRow(row);
      // The rows as they are now: a star may have turned meanwhile.
      put(appendRows(shown.current.rows, items), count);
      setHasMore(more);
    } catch (e) {
      if (gen === generation.current) fail(e, at);
    } finally {
      // A reload (or a trash, which ends in one) that started meanwhile owns
      // `inFlight` now, and the pages it dropped are asked for after it.
      if (gen === generation.current) inFlight.current = null;
      setLoadingMore(false);
    }
  }, [hasMore, journalId]);

  useEffect(() => {
    if (loading || !moreWanted.current) return;
    moreWanted.current = false;
    void loadMore();
  }, [loading, loadMore]);

  /**
   * A new untitled entry with an empty body in this list's journal (or the
   * engine's first listed journal outside any vault); resolves with its id, or
   * null when it failed or a creation is already running. A list filtered on a
   * vault journal passes it explicitly, so the entry is created in the vault.
   */
  const createEntry = useCallback(async (): Promise<string | null> => {
    if (creating.current) return null;
    creating.current = true;
    try {
      const id = await MemloreCore.createEntry('', journalId);
      markEntriesTouched([id]);
      return id;
    } catch (e) {
      fail(e, stateOf(journalId));
      return null;
    } finally {
      creating.current = false;
    }
  }, [journalId]);

  /** A change of one listed entry was refused: the list as the engine has it, then the error. */
  async function refused(id: string, e: unknown) {
    const code = errorCode(e);
    if (code === 'ERR_LOCKED') {
      vault.markLocked();
      return;
    }
    markEntriesTouched([id]);
    await refreshRef.current();
    // Gone or locked meanwhile: the list just read says it.
    if (code === 'ERR_NOT_FOUND' || code === 'ERR_SECOND_LOCK_REQUIRED') removeCachedRow(id);
    else setError(true);
  }

  // Bumped by each toggle of an entry: only its latest one settles on the engine's answer.
  const toggles = useRef(new Map<string, number>());

  /** Turns the row's star at once, then settles on the engine's value. Never rejects. */
  async function toggleFavorite(id: string): Promise<void> {
    const seq = (toggles.current.get(id) ?? 0) + 1;
    toggles.current.set(id, seq);
    const show = (favorite: (before: boolean) => boolean) => {
      const { rows: old, total: count } = shown.current;
      const row = old.find((item) => item.id === id);
      if (!row) return;
      const isFavorite = favorite(row.isFavorite);
      if (isFavorite === row.isFavorite) return;
      put(old.map((item) => (item === row ? { ...row, isFavorite } : item)), count);
    };
    show((before) => !before);
    try {
      const isFavorite = await MemloreCore.toggleEntryFavorite(id);
      markEntriesTouched([id]);
      if (seq !== toggles.current.get(id)) return;
      const cached = getCachedRow(id);
      if (cached) putCachedRow({ ...cached, isFavorite });
      show(() => isFavorite);
      // A reload under way may have read the star before.
      if (inFlight.current !== null) void refreshRef.current();
    } catch (e) {
      await refused(id, e);
    }
  }

  /**
   * Takes the row away at once, saves every open edit (at most 3 s), then moves
   * the entry to Trash, as the entry screen's menu does. Never rejects; the
   * list is read again either way, so a refusal brings the row back.
   */
  async function trash(id: string): Promise<void> {
    // A read under way may still bring the row, or pages counted with it.
    generation.current += 1;
    trashing.current += 1;
    const { rows: old, total: count } = shown.current;
    put(
      old.filter((row) => row.id !== id),
      count === null ? null : Math.max(0, count - 1),
    );
    let refusal: unknown = null;
    try {
      await flushAll(TRASH_FLUSH_MS);
      await MemloreCore.trashEntry(id);
      removeCachedRow(id);
      markEntriesTouched([id]);
    } catch (e) {
      refusal = e;
    }
    trashing.current -= 1;
    if (refusal === null) await refreshRef.current();
    else await refused(id, refusal);
  }

  // Read before the last lock change, or for another journal: never shown. Nor is "no
  // entries" once a sync brought some: there is no row to keep, so the list just loads.
  const since = rowsSince(readIn, { lock: lockState, sync });
  const stale = since === 'blank' || (since === 'reload' && rows.length === 0);
  return {
    view: lockState,
    rows: stale ? NO_ROWS : rows,
    total: stale ? null : total,
    hasMore: stale ? false : hasMore,
    loading: loading || (stale && !error),
    loadingMore,
    error,
    failure,
    refresh,
    loadMore,
    createEntry,
    toggleFavorite,
    trash,
  };
}

/**
 * One entry, read through `getEntry`. `notFound` when the list no longer shows
 * it (deleted, locked or invisible); `lockRequired` when it is locked and
 * listed redacted (ERR_SECOND_LOCK_REQUIRED: reveal, then bump `attempt` to
 * read again); `failed` for any other error. ERR_LOCKED shows the lock screen.
 */
export function useEntryDetail(id: string, attempt = 0) {
  const vault = useVault();
  const [detail, setDetail] = useState<EntryDetail | null>(null);
  const [loading, setLoading] = useState(true);
  const [notFound, setNotFound] = useState(false);
  const [lockRequired, setLockRequired] = useState(false);
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    let active = true;
    setDetail(null);
    setLoading(true);
    setNotFound(false);
    setLockRequired(false);
    setFailed(false);
    const asked = readBoth();
    MemloreCore.getEntry(id).then(
      (entry) => {
        if (!active) return;
        // Read before a lock change, a move or a sync, its row may be the old one.
        if (asked === readBoth()) putCachedRow(rowOf(entry));
        setDetail(entry);
        setLoading(false);
      },
      (e: unknown) => {
        if (!active) return;
        setLoading(false);
        const code = errorCode(e);
        if (code === 'ERR_LOCKED') {
          vault.markLocked();
        } else if (code === 'ERR_NOT_FOUND') {
          removeCachedRow(id);
          setNotFound(true);
        } else if (code === 'ERR_SECOND_LOCK_REQUIRED') {
          setLockRequired(true);
        } else {
          setFailed(true);
        }
      },
    );
    return () => {
      active = false;
    };
  }, [id, attempt]);

  return { detail, loading, notFound, lockRequired, failed };
}

/** Moving to Trash waits at most this long for the open entry's unsaved edits. */
const TRASH_FLUSH_MS = 3000; // the entry screen's own flush cap

/** What the entry screen's meta row shows and the actions below change. */
export interface EntryMeta {
  emotion: Emotion | null;
  isFavorite: boolean;
  /** Unix seconds. */
  entryDate: number;
  journalId: string;
  tags: Tag[];
}

/** An entry's second lock and invisibility, its journal's included. */
export interface EntryFlags {
  locked: boolean;
  invisible: boolean;
}

/** The fields that are also on the list's row (tags are not). */
type RowField = 'emotion' | 'isFavorite' | 'entryDate' | 'journalId';

function metaOf(row: EntryRow, tags: Tag[]): EntryMeta {
  const { emotion, isFavorite, entryDate, journalId } = row;
  return { emotion, isFavorite, entryDate, journalId, tags };
}

/**
 * The open entry's meta (emotion, favorite, date, journal, tags) and the
 * actions that change it. `meta` starts from the list's cached row (tags
 * empty), then follows `detail` from `useEntryDetail` once it is read; null
 * while neither is known, and every action then resolves false.
 *
 * Every action shows its change at once, reverts it when the engine refuses,
 * updates the row cache on success, and resolves true when the change was
 * stored. It never rejects:
 * - ERR_LOCKED shows the lock screen;
 * - ERR_NOT_FOUND for the entry sets `notFound` (the screen goes back, as for
 *   `useEntryDetail`) and drops its cached row. `move` and `addTag` also get
 *   it for a journal or tag that is gone: they ask `getEntry` and set
 *   `notFound` only when the entry is gone too; otherwise they just resolve
 *   false (refresh the picker).
 * - anything else just resolves false.
 */
export function useEntryActions(id: string, detail: EntryDetail | null) {
  const vault = useVault();
  const [meta, setMeta] = useState<EntryMeta | null>(() => {
    const row = getCachedRow(id);
    return row ? metaOf(row, []) : null;
  });
  const [notFound, setNotFound] = useState(false);
  // The current meta, read by actions that run before React re-renders.
  const metaRef = useRef(meta);
  // Bumped by each change of a field: only the latest change settles or reverts it.
  const seqs = useRef<Record<RowField, number>>({
    emotion: 0,
    isFavorite: 0,
    entryDate: 0,
    journalId: 0,
  });
  const trashing = useRef(false);
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  // The open entry: its title and text are saved elsewhere (`useEntryDoc`), its
  // media too. Again when it closes, for a save that lands after the list's read.
  useEffect(() => {
    markEntriesTouched([id]);
    return () => markEntriesTouched([id]);
  }, [id]);

  useEffect(() => {
    if (!detail) return;
    metaRef.current = metaOf(detail, detail.tags);
    setMeta(metaRef.current);
  }, [detail]);

  function update(fn: (m: EntryMeta) => EntryMeta) {
    if (!metaRef.current) return;
    metaRef.current = fn(metaRef.current);
    if (mounted.current) setMeta(metaRef.current);
  }

  /** Whether `getEntry` still reads the entry (anything but ERR_NOT_FOUND counts as yes). */
  async function entryListed(): Promise<boolean> {
    try {
      await MemloreCore.getEntry(id);
      return true;
    } catch (e) {
      return errorCode(e) !== 'ERR_NOT_FOUND';
    }
  }

  /** `other`: the call also names a journal or tag, which may be the one gone. */
  async function fail(e: unknown, other: boolean) {
    const code = errorCode(e);
    if (code === 'ERR_LOCKED') {
      vault.markLocked();
      return;
    }
    if (code !== 'ERR_NOT_FOUND' || (other && (await entryListed()))) return;
    removeCachedRow(id);
    if (mounted.current) setNotFound(true);
  }

  /** Shows `value` at once; `call` resolves with the stored value when the engine says it. */
  async function change<K extends RowField>(
    field: K,
    value: EntryMeta[K],
    call: () => Promise<EntryMeta[K] | void>,
    other = false,
  ): Promise<boolean> {
    if (!metaRef.current) return false;
    const before = metaRef.current[field];
    const seq = ++seqs.current[field];
    // The cached row follows the screen: a slow, older call changes neither.
    const settleOn = (settled: EntryMeta[K]) => {
      if (seq !== seqs.current[field]) return;
      update((m) => ({ ...m, [field]: settled }));
      const row = getCachedRow(id);
      if (row) putCachedRow({ ...row, [field]: settled });
    };
    update((m) => ({ ...m, [field]: value }));
    try {
      const result = await call();
      markEntriesTouched([id]);
      settleOn(result === undefined ? value : result);
      return true;
    } catch (e) {
      settleOn(before);
      await fail(e, other);
      return false;
    }
  }

  /** null clears the emotion. */
  const setEmotion = useCallback(
    (emotion: Emotion | null) =>
      change('emotion', emotion, () => MemloreCore.setEntryEmotion(id, emotion)),
    [id],
  );

  /** Settles on the engine's value, so quick taps never drift. */
  const toggleFavorite = useCallback(async () => {
    if (!metaRef.current) return false;
    const next = !metaRef.current.isFavorite;
    return change('isFavorite', next, () => MemloreCore.toggleEntryFavorite(id));
  }, [id]);

  /** Unix seconds; a fraction is dropped. */
  const setDate = useCallback(
    (unixSeconds: number) => {
      const secs = Math.floor(unixSeconds);
      return change('entryDate', secs, () => MemloreCore.setEntryDate(id, secs));
    },
    [id],
  );

  /** Into another listed journal. */
  const move = useCallback(
    (journalId: string) =>
      change(
        'journalId',
        journalId,
        async () => {
          await MemloreCore.moveEntry(id, journalId);
          // Into a locked journal, the entry is locked with it: the cached row, which says
          // it is not, goes, and the next read of the entry puts it back if it may.
          markEntryListsDirty();
          removeCachedRow(id);
        },
        true,
      ),
    [id],
  );

  /** Takes the whole tag so its pill shows its name at once. */
  const addTag = useCallback(
    async (tag: Tag) => {
      if (!metaRef.current) return false;
      if (metaRef.current.tags.some((t) => t.id === tag.id)) return true;
      update((m) => ({ ...m, tags: [...m.tags, tag] }));
      try {
        await MemloreCore.addTagToEntry(id, tag.id);
        return true;
      } catch (e) {
        update((m) => ({ ...m, tags: m.tags.filter((t) => t.id !== tag.id) }));
        await fail(e, true);
        return false;
      }
    },
    [id],
  );

  const removeTag = useCallback(
    async (tagId: string) => {
      const tag = metaRef.current?.tags.find((t) => t.id === tagId);
      if (!tag) return false;
      update((m) => ({ ...m, tags: m.tags.filter((t) => t.id !== tagId) }));
      try {
        await MemloreCore.removeTagFromEntry(id, tagId);
        return true;
      } catch (e) {
        update((m) => (m.tags.some((t) => t.id === tagId) ? m : { ...m, tags: [...m.tags, tag] }));
        await fail(e, false);
        return false;
      }
    },
    [id],
  );

  /**
   * Saves every open edit first (at most 2 s), then moves the entry to Trash
   * and drops its cached row. The caller goes back; the leave must not flush
   * again (the entry is gone, so a save would answer ERR_NOT_FOUND).
   */
  const trash = useCallback(async () => {
    if (trashing.current) return false;
    trashing.current = true;
    try {
      await flushAll(TRASH_FLUSH_MS);
      await MemloreCore.trashEntry(id);
      markEntriesTouched([id]);
      removeCachedRow(id);
      return true;
    } catch (e) {
      await fail(e, false);
      return false;
    } finally {
      trashing.current = false;
    }
  }, [id]);

  /**
   * Whether the entry is locked and invisible now, its journal's flags
   * included (e.g. after a move). A refusal for the lock or a gone entry
   * (ERR_SECOND_LOCK_REQUIRED, ERR_NOT_FOUND, ERR_LOCKED) counts as both;
   * null when the read failed otherwise (callers count it as both too, after
   * saving what is open).
   */
  const readFlags = useCallback(async (): Promise<EntryFlags | null> => {
    try {
      const entry = await MemloreCore.getEntry(id);
      return { locked: entry.isLocked, invisible: entry.isInvisible };
    } catch (e) {
      const code = errorCode(e);
      const refused =
        code === 'ERR_SECOND_LOCK_REQUIRED' || code === 'ERR_NOT_FOUND' || code === 'ERR_LOCKED';
      return refused ? { locked: true, invisible: true } : null;
    }
  }, [id]);

  /**
   * Locks or unlocks the entry with the second lock and resolves whether it
   * is locked now (its journal's lock still counts after an unlock; an entry
   * that cannot be read back counts as locked). Locking saves every open edit
   * first (at most 2 s): once locked, a save while not revealed is refused.
   * Unlike the other actions it rejects with the module's error, so the screen
   * can ask for the reveal (ERR_SECOND_LOCK_REQUIRED) or show the engine's
   * text (ERR_IO, e.g. an entry in Trash); ERR_LOCKED and ERR_NOT_FOUND are
   * also handled as above.
   */
  const setLocked = useCallback(
    async (locked: boolean): Promise<boolean> => {
      if (locked) await flushAll(TRASH_FLUSH_MS);
      try {
        await MemloreCore.setEntryLocked(id, locked);
      } catch (e) {
        await fail(e, false);
        throw e;
      }
      markEntriesTouched([id]);
      markEntryListsDirty();
      if (locked) {
        // Its plain copy must not outlive the lock (the cache never holds a locked row).
        removeCachedRow(id);
        return true;
      }
      return (await readFlags())?.locked ?? true;
    },
    [id],
  );

  /**
   * Moves the entry into the open invisible vault, or out of it, and resolves
   * its flags read back (null when that read failed): moving in clears its
   * own second lock (engine rule), but a locked or invisible journal still
   * counts. Moving in needs an open vault. It stays listed while the vault is
   * open, so no save is needed first. Like `setLocked` it rejects with the
   * module's error (any refusal but ERR_LOCKED and ERR_NOT_FOUND is the
   * generic "Unable to update"); those two are also handled as above.
   */
  const setInvisible = useCallback(
    async (invisible: boolean): Promise<EntryFlags | null> => {
      try {
        await MemloreCore.setEntryInvisible(id, invisible);
      } catch (e) {
        await fail(e, false);
        throw e;
      }
      markEntriesTouched([id]);
      markEntryListsDirty();
      // The cache never holds an invisible row.
      if (invisible) removeCachedRow(id);
      return readFlags();
    },
    [id],
  );

  return {
    meta,
    notFound,
    setEmotion,
    toggleFavorite,
    setDate,
    move,
    addTag,
    removeTag,
    trash,
    setLocked,
    setInvisible,
    readFlags,
  };
}
