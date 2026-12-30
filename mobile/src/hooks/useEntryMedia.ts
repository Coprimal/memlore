import { useCallback, useEffect, useRef, useState } from 'react';

import MemloreCore, {
  type EntryMedia,
  type MediaPreview,
  type MemloreErrorCode,
} from '@/modules/memlore-core';
import { useLockSession } from '@/src/hooks/useLockSession';
import { errorCode, useVault } from '@/src/hooks/useVault';

/** The most one pick can take (native allows no more either). */
const PICK_LIMIT = 10;

/**
 * What an attach added (nothing after a cancel), or why nothing was; `limitMb`
 * is ERR_MEDIA_TOO_LARGE's limit, null when it is not known.
 */
export type AddMediaResult =
  | { added: EntryMedia[] }
  | { error: MemloreErrorCode; limitMb: number | null };

/**
 * An entry's media, inline and attached, in the desktop's order: read on mount
 * and by `reload`; an older answer is dropped. `error` is a failed read, which
 * keeps the last list; ERR_LOCKED shows the lock screen instead, and
 * ERR_NOT_FOUND or ERR_SECOND_LOCK_REQUIRED (the entry is gone or locked)
 * empties the list. A reveal or re-lock (the lock session's `generation`)
 * reads again, and the list read before it is never returned (fail closed).
 * Components use this, never the native module.
 *
 * A picture shown before `lockGeneration` changed must go: `loadPreview` may
 * refuse it now.
 *
 * `loadPreview` rejects with the module's error; `open`, `pick`, `capture` and
 * `removeUnreferenced` never reject. The last three also work after the screen
 * is gone: an attach can outlast it.
 */
export function useEntryMedia(entryId: string) {
  const vault = useVault();
  const { generation: lockGeneration } = useLockSession();
  // The entry and lock state a list belongs to.
  const key = `${lockGeneration}:${entryId}`;
  const [read, setRead] = useState<{ key: string; media: EntryMedia[] }>({ key, media: NO_MEDIA });
  const [error, setError] = useState(false);
  const [openingId, setOpeningId] = useState<string | null>(null);
  // The same, for a second tap before React re-renders.
  const opening = useRef(false);
  // Bumped by each read and on unmount: an older answer is dropped.
  const generation = useRef(0);
  // From the call to its answer: the picker is open, or an ingest runs.
  const [adding, setAdding] = useState(false);
  // The same, for a second call before React re-renders.
  const addingNow = useRef(false);
  const [cameraAvailable, setCameraAvailable] = useState(false);
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    MemloreCore.isCameraAvailable()
      .then((available) => {
        if (mounted.current) setCameraAvailable(available);
      })
      // The camera is just not offered.
      .catch(() => {});
    return () => {
      mounted.current = false;
      generation.current += 1;
    };
  }, []);

  const reload = useCallback(async () => {
    const gen = ++generation.current;
    try {
      const media = await MemloreCore.listEntryMedia(entryId);
      if (gen !== generation.current) return;
      setRead({ key, media });
      setError(false);
    } catch (e) {
      if (gen !== generation.current) return;
      const code = errorCode(e);
      if (code === 'ERR_LOCKED') vault.markLocked();
      else if (code === 'ERR_SECOND_LOCK_REQUIRED' || code === 'ERR_NOT_FOUND') {
        setRead({ key, media: NO_MEDIA });
        setError(false);
      } else setError(true);
    }
  }, [entryId, key]);

  useEffect(() => {
    void reload();
  }, [reload]);

  /**
   * One item's picture; its identity never changes (the DOM editor gets it as
   * a prop). Can take over a minute when the cloud is slow. ERR_LOCKED also
   * shows the lock screen.
   */
  const loadPreview = useCallback(async (mediaId: string): Promise<MediaPreview> => {
    try {
      return await MemloreCore.mediaPreview(mediaId);
    } catch (e) {
      if (errorCode(e) === 'ERR_LOCKED') vault.markLocked();
      throw e;
    }
  }, []);

  /**
   * Opens one item in the viewer: `openingId` is set at once and cleared when
   * the viewer is up or the call failed. Resolves null, or the failure's code
   * (ERR_IO when unknown; ERR_LOCKED already shows the lock screen). Ignored
   * (null) while another item is opening.
   */
  const open = useCallback(async (mediaId: string): Promise<MemloreErrorCode | null> => {
    if (opening.current) return null;
    opening.current = true;
    setOpeningId(mediaId);
    try {
      await MemloreCore.openMedia(mediaId);
      return null;
    } catch (e) {
      const code = errorCode(e) ?? 'ERR_IO';
      if (code === 'ERR_LOCKED') vault.markLocked();
      return code;
    } finally {
      opening.current = false;
      setOpeningId(null);
    }
  }, []);

  /** Runs one attach; `added: []` while another one runs. */
  const add = useCallback(async (attach: () => Promise<EntryMedia[]>): Promise<AddMediaResult> => {
    if (addingNow.current) return { added: [] };
    addingNow.current = true;
    setAdding(true);
    try {
      return { added: await attach() };
    } catch (e) {
      const code = errorCode(e) ?? 'ERR_IO';
      // Not once the screen is gone: the lock that refused this may be over.
      if (code === 'ERR_LOCKED' && mounted.current) vault.markLocked();
      return { error: code, limitMb: code === 'ERR_MEDIA_TOO_LARGE' ? limitMbOf(e) : null };
    } finally {
      addingNow.current = false;
      setAdding(false);
    }
  }, []);

  /**
   * Opens the photo picker and attaches what the user picks. Only the media
   * rows and files are made: the caller inserts the nodes and saves at once.
   * Call it when no sheet or alert is on screen any more.
   */
  const pick = useCallback(
    () => add(() => MemloreCore.pickMedia(entryId, PICK_LIMIT)),
    [add, entryId],
  );

  /** Takes one photo and attaches it, like `pick`; only when `cameraAvailable`. */
  const capture = useCallback(
    () =>
      add(async () => {
        const photo = await MemloreCore.captureMedia(entryId);
        return photo ? [photo] : [];
      }),
    [add, entryId],
  );

  /**
   * Deletes those of `ids` (attached since the last unlock) that the entry's
   * STORED document does not show: save it first. A refusal is ignored: the
   * vault's next lock deletes them, or has already.
   */
  const removeUnreferenced = useCallback(
    async (ids: string[]): Promise<void> => {
      if (ids.length === 0) return;
      try {
        await MemloreCore.removeUnreferencedMedia(entryId, ids);
      } catch {
        // Locked, hidden or gone meanwhile.
      }
    },
    [entryId],
  );

  return {
    // Read for another entry, or before the last reveal or re-lock: never shown.
    media: read.key === key ? read.media : NO_MEDIA,
    error,
    reload,
    loadPreview,
    open,
    openingId,
    pick,
    capture,
    cameraAvailable,
    adding,
    removeUnreferenced,
    lockGeneration,
  };
}

const NO_MEDIA: EntryMedia[] = [];

/** Native names the limit only in the error's text ("… the limit of N bytes"). */
function limitMbOf(e: unknown): number | null {
  if (typeof e !== 'object' || e === null || !('message' in e)) return null;
  const bytes = Number(/limit of (\d+) bytes/.exec(String(e.message))?.[1]);
  return bytes > 0 && bytes < Number.MAX_SAFE_INTEGER ? Math.round(bytes / (1024 * 1024)) : null;
}
