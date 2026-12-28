import { useCallback, useEffect, useRef, useState } from 'react';

import MemloreCore, {
  type EntryMedia,
  type MediaPreview,
  type MemloreErrorCode,
} from '@/modules/memlore-core';
import { useLockSession } from '@/src/hooks/useLockSession';
import { errorCode, useVault } from '@/src/hooks/useVault';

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
 * `loadPreview` rejects with the module's error; `open` never rejects.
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

  useEffect(() => {
    return () => {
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

  return {
    // Read for another entry, or before the last reveal or re-lock: never shown.
    media: read.key === key ? read.media : NO_MEDIA,
    error,
    reload,
    loadPreview,
    open,
    openingId,
    lockGeneration,
  };
}

const NO_MEDIA: EntryMedia[] = [];
