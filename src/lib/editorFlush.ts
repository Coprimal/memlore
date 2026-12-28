/**
 * Flushes the debounced saves of every mounted `EditorPanel` on demand, for a
 * caller about to end the process without unmounting React (`restartApp` in
 * `useUpdater.ts`). A set, not one slot: the
 * map overlay mounts a second panel.
 */
const flushers = new Set<() => Promise<void>>()

/**
 * Returns the unregister function. `flush` rejects when a save failed.
 *
 * One run at a time per panel: a call made while a flush is still running
 * joins it. Two flush loops on one panel would each make the other's save
 * stale, so neither would ever see its own save land.
 */
export function registerEditorFlush(flush: () => Promise<void>): () => void {
  let running: Promise<void> | null = null
  const single = (): Promise<void> => {
    running ??= flush().finally(() => {
      running = null
    })
    return running
  }
  flushers.add(single)
  return () => {
    flushers.delete(single)
  }
}

/** Resolves once every panel's unsaved text is stored; rejects if one is not. */
export async function flushEditors(): Promise<void> {
  await Promise.all([...flushers].map((flush) => flush()))
}
