import { useCallback, useEffect, useRef, useSyncExternalStore } from 'react';

import MemloreCore, { type EntryRow } from '@/modules/memlore-core';
import {
  dropThumbs,
  type EntryThumb,
  getThumb,
  setThumb,
  subscribeThumb,
  thumbEpoch,
} from '@/src/lib/thumbCache';

/** The most ids one `entryThumbs` call takes. */
const BATCH = 50;

/**
 * Loads the thumbnails of the Entries list, after its rows are on screen: a new
 * page asks only for its own rows, a reload for the rows it read again (a
 * picture already here is kept while its media item is still the entry's
 * first). Local files only, one picture at a time, so an entry opened
 * meanwhile does not wait for its own. Pass `readable` rows only: a covered
 * row is never asked about.
 *
 * `view` is the state the rows were read in (`useEntries`): a change of it
 * drops every picture. What arrives after that, after a reload, or after the
 * screen went (a vault lock) is dropped. A row reads its own with
 * `useEntryThumb`, so an arrival renders that row alone.
 */
export function useEntryThumbs(rows: EntryRow[], view: string): void {
  const last = useRef<{ rows: EntryRow[]; view: string }>({ rows: [], view });
  // Bumped by a reload, a new view and on unmount: older loads stop.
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
    last.current = { rows, view };
    if (before.view !== view) dropThumbs();
    // A next page keeps the row objects before it; a reload makes new ones.
    const appended =
      before.view === view &&
      before.rows.length <= rows.length &&
      before.rows.every((row, i) => row === rows[i]);
    if (!appended) generation.current += 1;
    const ids = (appended ? rows.slice(before.rows.length) : rows).map((row) => row.id);
    if (ids.length === 0) return;
    const run = generation.current;
    const epoch = thumbEpoch();
    const current = () => run === generation.current && epoch === thumbEpoch();
    tail.current = tail.current.then(() => loadThumbs(ids, current));
  }, [rows, view]);
}

/** Never rejects: a row just keeps its full width, and the list's own reads report a lock. */
async function loadThumbs(ids: string[], current: () => boolean): Promise<void> {
  for (let start = 0; start < ids.length && current(); start += BATCH) {
    const batch = ids.slice(start, start + BATCH);
    let first: Map<string, string>;
    try {
      const found = await MemloreCore.entryThumbs(batch);
      first = new Map(found.map((thumb) => [thumb.entryId, thumb.mediaId]));
    } catch {
      return;
    }
    for (const entryId of batch) {
      if (!current()) return;
      const mediaId = first.get(entryId);
      if (mediaId === undefined) setThumb(entryId, null);
      else if (getThumb(entryId)?.mediaId !== mediaId) {
        const thumb = await loadThumb(mediaId);
        if (!current()) return;
        setThumb(entryId, thumb);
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
