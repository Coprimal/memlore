/**
 * Delay for the body autosave timer: the trailing debounce, cut short so the
 * save fires at most `maxWaitMs` after the first edit no save covers yet
 * (`firstEditAt`, null when there is none).
 */
export function autosaveDelay(
  now: number,
  firstEditAt: number | null,
  debounceMs: number,
  maxWaitMs: number,
): number {
  if (firstEditAt === null) return debounceMs
  return Math.min(debounceMs, Math.max(0, firstEditAt + maxWaitMs - now))
}

export interface TimerRef {
  current: ReturnType<typeof setTimeout> | null
}

/** (Re)starts the timer in `ref`, which is null again before `run`: a set ref always means pending. */
export function armTimer(ref: TimerRef, run: () => void, delayMs: number): void {
  if (ref.current) clearTimeout(ref.current)
  ref.current = setTimeout(() => {
    ref.current = null
    run()
  }, delayMs)
}
