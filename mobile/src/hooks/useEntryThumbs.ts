import { useCallback, useEffect, useRef, useSyncExternalStore } from 'react';

import MemloreCore, { type EntryRow } from '@/modules/memlore-core';
import {
  dropThumbs,
  type EntryThumb,
  forgetThumb,
  getThumb,
  setThumb,
  subscribeThumb,
  thumbEpoch,
} from '@/src/lib/thumbCache';

/** The most ids one `entryThumbs` call takes. */
const BATCH = 50;

// Bumped once the rows of a list that a sync changed were all read again.
let rechecks = 0;
const recheckListeners = new Set<() => void>();

function subscribeRechecks(listener: () => void): () => void {
  recheckListeners.add(listener);
  return () => recheckListeners.delete(listener);
}

const readRechecks = () => rechecks;

/**
 * Every row's picture may be another one now, though the row is the same: all are
 * asked for again, and stay on screen until their own answer.
 */
export function recheckEntryThumbs(): void {
  rechecks += 1;
  for (const listener of recheckListeners) listener();
}

/**
 * Loads the thumbnails of the Entries list, after its rows are on screen: only
 * those of rows that are new or not the object they were (a next page, an entry
 * changed here), or of every row after `recheckEntryThumbs`. A picture already
 * here is kept while its media item is still the entry's first. Local files
 * only, one picture at a time, so an entry opened meanwhile does not wait for
 * its own. Pass `readable` rows only: a covered row is never asked about.
 *
 * `view` is the state the rows were read in (`useEntries`): a change of it
 * drops every picture. What arrives after that, or after the screen went (a
 * vault lock), is dropped; so is the picture of a row that left `rows`, which
 * may be covered now, and what arrives for it later. A row reads its own with
 * `useEntryThumb`, so an arrival renders that row alone.
 */
export function useEntryThumbs(rows: EntryRow[], view: string): void {
  const recheck = useSyncExternalStore(subscribeRechecks, readRechecks, readRechecks);
  const last = useRef<{ rows: EntryRow[]; view: string; recheck: number }>({
    rows: [],
    view,
    recheck,
  });
  // The ids in `rows`: no other entry's picture is kept.
  const listed = useRef<ReadonlySet<string>>(new Set());
  // Bumped by a recheck, a new view and on unmount: older loads stop.
  const generation = useRef(0);
  // Pages load one after the other.
  const tail = useRef<Promise<void>>(Promise.resolve());

  useEffect(() => {
    return () => {
      generation.current += 1;
    };
  }, []);

  useEffect(() => {
    const before = last.current;
    last.current = { rows, view, recheck };
    listed.current = new Set(rows.map((row) => row.id));
    if (before.view !== view) dropThumbs();
    else for (const row of before.rows) if (!listed.current.has(row.id)) forgetThumb(row.id);
    const all = before.view !== view || before.recheck !== recheck;
    if (all) generation.current += 1;
    const known = new Set(all ? [] : before.rows);
    const ids = rows.filter((row) => !known.has(row)).map((row) => row.id);
    if (ids.length === 0) return;
    const run = generation.current;
    const epoch = thumbEpoch();
    const current = () => run === generation.current && epoch === thumbEpoch();
    const wanted = (id: string) => current() && listed.current.has(id);
    tail.current = tail.current.then(() => loadThumbs(ids, current, wanted));
  }, [rows, view, recheck]);
}

/** Never rejects: a row just keeps its full width, and the list's own reads report a lock. */
async function loadThumbs(
  ids: string[],
  current: () => boolean,
  wanted: (id: string) => boolean,
): Promise<void> {
  for (let start = 0; start < ids.length && current(); start += BATCH) {
    const batch = ids.slice(start, start + BATCH).filter(wanted);
    if (batch.length === 0) continue;
    let first: Map<string, string>;
    try {
      const found = await MemloreCore.entryThumbs(batch);
      first = new Map(found.map((thumb) => [thumb.entryId, thumb.mediaId]));
    } catch {
      return;
    }
    for (const entryId of batch) {
      if (!current()) return;
      if (!wanted(entryId)) continue;
      const mediaId = first.get(entryId);
      if (mediaId === undefined) setThumb(entryId, null);
      else if (getThumb(entryId)?.mediaId !== mediaId) {
        const thumb = await loadThumb(mediaId);
        if (!current()) return;
        if (wanted(entryId)) setThumb(entryId, thumb);
      }
    }
  }
}

async function loadThumb(mediaId: string): Promise<EntryThumb | null> {
  try {
    const { dataUrl, kind } = await MemloreCore.localThumbnail(mediaId);
    return dataUrl ? { mediaId, dataUrl, isVideo: kind === 'video' } : null;
  } catch {
    // Its entry or file went meanwhile.
    return null;
  }
}

/** The entry's thumbnail, or null while it has none. */
export function useEntryThumb(entryId: string): EntryThumb | null {
  const subscribe = useCallback(
    (listener: () => void) => subscribeThumb(entryId, listener),
    [entryId],
  );
  const read = () => getThumb(entryId);
  return useSyncExternalStore(subscribe, read, read);
}
