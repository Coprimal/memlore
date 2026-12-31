import { finishActiveDictation, isDictationActive, type DictationEndReason } from './dictation'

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

/** The longest that a caller waits for the text of a dictation that it ended. */
const DICTATION_FLUSH_TIMEOUT_MS = 2000

/**
 * Ends the active dictation, if there is one, and stores its text while that is
 * still possible. Never rejects: what the caller does next must happen anyway.
 */
export async function finishDictationAndSave(reason: DictationEndReason): Promise<void> {
  if (!isDictationActive()) return
  let timer: ReturnType<typeof setTimeout> | undefined
  try {
    try {
      finishActiveDictation(reason)
    } finally {
      // Also when that threw: earlier sentences may still wait for the autosave.
      const timeout = new Promise<never>((_, reject) => {
        timer = setTimeout(
          () => reject(new Error('editor flush timed out')),
          DICTATION_FLUSH_TIMEOUT_MS,
        )
      })
      await Promise.race([flushEditors(), timeout])
    }
  } catch (error) {
    // The kind only: an editor's error could quote the entry.
    const kind = error instanceof Error ? error.name : typeof error
    console.warn('[dictation] storing the dictated text failed:', kind)
  } finally {
    clearTimeout(timer)
  }
}
