import { finishActiveDictation, type DictationEndReason } from './dictation'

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

/** The longest that a lock or a delete waits for one step before it goes on. */
const STEP_TIMEOUT_MS = 2000

/** Settles like `work`, but rejects when that takes longer than 2 seconds. */
export async function inTime(work: Promise<void>): Promise<void> {
  let timer: ReturnType<typeof setTimeout> | undefined
  const timeout = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new Error('timed out')), STEP_TIMEOUT_MS)
  })
  try {
    await Promise.race([work, timeout])
  } finally {
    clearTimeout(timer)
  }
}

/**
 * Ends the active dictation, if there is one, and stores all unsaved text while
 * that is still possible. Never rejects: what the caller does next must happen anyway.
 */
export async function finishDictationAndSave(reason: DictationEndReason): Promise<void> {
  try {
    try {
      finishActiveDictation(reason)
    } finally {
      // Also when that threw: earlier text may still wait for the autosave.
      await inTime(flushEditors())
    }
  } catch (error) {
    // The kind only: an editor's error could quote the entry.
    const kind = error instanceof Error ? error.name : typeof error
    console.warn('[editor] storing the unsaved text failed:', kind)
  }
}
