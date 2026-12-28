/**
 * Flushes the debounced saves of every mounted `EditorPanel` on demand, for a
 * caller about to end the process without unmounting React (`restartApp` in
 * `useUpdater.ts`). A set, not one slot: the
 * map overlay mounts a second panel.
 */
const flushers = new Set<() => Promise<void>>()

/** Returns the unregister function. `flush` rejects when a save failed. */
export function registerEditorFlush(flush: () => Promise<void>): () => void {
  flushers.add(flush)
  return () => {
    flushers.delete(flush)
  }
}

/** Resolves once every panel's unsaved text is stored; rejects if one is not. */
export async function flushEditors(): Promise<void> {
  await Promise.all([...flushers].map((flush) => flush()))
}
