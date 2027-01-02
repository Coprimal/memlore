import { useCallback, useEffect, useRef, useState } from 'react';

import MemloreCore, {
  type EntryMedia,
  type MediaPreview,
  type MemloreErrorCode,
} from '@/modules/memlore-core';
import { useEntryListsDirty, useEntryListsLocked } from '@/src/hooks/useEntries';
import { noteActivity, useLockSession } from '@/src/hooks/useLockSession';
import { useReduceMotion } from '@/src/hooks/useReduceMotion';
import { errorCode, useVault } from '@/src/hooks/useVault';
import { closeGap } from '@/src/theme/motion';

/** The most one pick can take (native allows no more either). */
const PICK_LIMIT = 10;
/** How often an open camera counts as activity; the shortest idle interval is a minute. */
const CAPTURE_ACTIVITY_MS = 10_000;
/** Until then: the longest take is 300 s, plus its conversion. A camera left open still re-locks. */
const CAPTURE_ACTIVITY_MAX_MS = 10 * 60_000;

/**
 * What an attach added (nothing after a cancel), or why nothing was; `limitMb`
 * is ERR_MEDIA_TOO_LARGE's limit, null when it is not known.
 */
export type AddMediaResult =
  | { added: EntryMedia[] }
  | { error: MemloreErrorCode; limitMb: number | null };

/**
 * An entry's media, inline and attached, in the desktop's order: read on mount,
 * by `reload`, and when a sync or a lock change may have changed what it shows;
 * an older answer is dropped. `error` is a failed read, which keeps the list
 * only when it was read since that change; ERR_LOCKED shows the lock screen
 * instead, and ERR_NOT_FOUND or ERR_SECOND_LOCK_REQUIRED (the entry is gone or
 * locked) empties the list. A reveal, a re-lock or a lock change made on this
 * phone also hides the list read before it at once (fail closed); after a sync
 * it stays until the new read answers. Components use this, never the native
 * module.
 *
 * A picture shown before `pictureEpoch` changed must go: `loadPreview` may
 * refuse it now. It changes at once with a lock on this phone; after a sync, only
 * when the engine refuses the entry or one of the pictures, which are asked about
 * while they stay on screen.
 *
 * `loadPreview` rejects with the module's error; `open`, `pick`, `capture`,
 * `removeUnreferenced` and `deleteMemo` never reject. `pick`, `capture` and
 * `removeUnreferenced` also work after the screen is gone: an attach can outlast it.
 */
export function useEntryMedia(entryId: string) {
  const vault = useVault();
  const reduceMotion = useReduceMotion();
  const { generation: lockGeneration } = useLockSession();
  // Both only grow, so their sum changes with each.
  const lockEpoch = lockGeneration + useEntryListsLocked();
  const changes = useEntryListsDirty();
  // The entry and lock state a list belongs to.
  const key = `${lockEpoch}:${entryId}`;
  const [read, setRead] = useState<{ key: string; changes: number; media: EntryMedia[] }>({
    key,
    changes,
    media: NO_MEDIA,
  });
  // The items whose picture may be on screen: the entry can show one of another entry.
  // True once one came: a second load that fails does not take the first one's away.
  const pictures = useRef(new Map<string, boolean>());
  // Counts the reads that refused the entry or one of these.
  const [refusals, setRefusals] = useState(0);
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
      setRead({ key, changes, media });
      setError(false);
      // The entry's own may show, as it does. Another entry's may be hidden now.
      const own = new Set(media.map((item) => item.id));
      const others = [...pictures.current.keys()].filter((id) => !own.has(id));
      const refused = (await Promise.all(others.map(isRefused))).some(Boolean);
      if (refused && gen === generation.current) dropPictures();
    } catch (e) {
      if (gen !== generation.current) return;
      const code = errorCode(e);
      if (code === 'ERR_LOCKED') {
        vault.markLocked();
        return;
      }
      const gone = code === 'ERR_SECOND_LOCK_REQUIRED' || code === 'ERR_NOT_FOUND';
      setRead((last) =>
        !gone && last.key === key && last.changes === changes
          ? last
          : { key, changes, media: NO_MEDIA },
      );
      setError(!gone);
      dropPictures();
    }
  }, [entryId, key, changes]);

  /** They go at once, and those on screen are asked for again. */
  function dropPictures() {
    pictures.current.clear();
    setRefusals((count) => count + 1);
  }

  useEffect(() => {
    void reload();
  }, [reload]);

  /**
   * One item's picture; its identity never changes (the DOM editor gets it as
   * a prop). Can take over a minute when the cloud is slow. ERR_LOCKED also
   * shows the lock screen.
   */
  const loadPreview = useCallback(async (mediaId: string): Promise<MediaPreview> => {
    // From here on: an answer from before a lock can still come after it.
    if (!pictures.current.has(mediaId)) pictures.current.set(mediaId, false);
    const none = () => {
      if (!pictures.current.get(mediaId)) pictures.current.delete(mediaId);
    };
    try {
      const preview = await MemloreCore.mediaPreview(mediaId);
      if (preview.dataUrl) pictures.current.set(mediaId, true);
      else none();
      return preview;
    } catch (e) {
      none();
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

  /**
   * Takes one photo or video and attaches it, like `pick`; only when `cameraAvailable`. The camera
   * and the conversion after it count as activity: nothing is touched here meanwhile, and a re-lock
   * would close the camera and delete the take. Not once the screen is gone.
   */
  const capture = useCallback(
    () =>
      add(async () => {
        const start = Date.now();
        noteActivity();
        const timer = setInterval(() => {
          if (mounted.current && Date.now() - start < CAPTURE_ACTIVITY_MAX_MS) noteActivity();
          else clearInterval(timer);
        }, CAPTURE_ACTIVITY_MS);
        try {
          const taken = await MemloreCore.captureMedia(entryId);
          return taken ? [taken] : [];
        } finally {
          clearInterval(timer);
        }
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

  /**
   * Deletes one voice memo of this entry, on every device that syncs; it leaves the list once it
   * is gone. Resolves null, also when another device had deleted it before, or the failure's code
   * (ERR_IO when unknown; ERR_LOCKED already shows the lock screen). Call `reload` after it: a read
   * that began before could bring it back.
   */
  const deleteMemo = useCallback(
    async (mediaId: string): Promise<MemloreErrorCode | null> => {
      try {
        await MemloreCore.deleteAudioMemo(entryId, mediaId);
      } catch (e) {
        const code = errorCode(e) ?? 'ERR_IO';
        // Not once the screen is gone: the lock that refused this may be over.
        if (code === 'ERR_LOCKED' && mounted.current) vault.markLocked();
        if (code !== 'ERR_NOT_FOUND') return code;
      }
      if (!mounted.current) return null;
      closeGap(reduceMotion);
      setRead((last) => ({ ...last, media: last.media.filter((item) => item.id !== mediaId) }));
      return null;
    },
    [entryId, reduceMotion],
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
    deleteMemo,
    pictureEpoch: lockEpoch + refusals,
  };
}

const NO_MEDIA: EntryMedia[] = [];

/** Whether the engine no longer shows this item. Local files only: nothing is downloaded. */
async function isRefused(mediaId: string): Promise<boolean> {
  try {
    await MemloreCore.localThumbnail(mediaId);
    return false;
  } catch {
    return true;
  }
}

/** Native names the limit only in the error's text ("… the limit of N bytes"). */
function limitMbOf(e: unknown): number | null {
  if (typeof e !== 'object' || e === null || !('message' in e)) return null;
  const bytes = Number(/limit of (\d+) bytes/.exec(String(e.message))?.[1]);
  return bytes > 0 && bytes < Number.MAX_SAFE_INTEGER ? Math.round(bytes / (1024 * 1024)) : null;
}
