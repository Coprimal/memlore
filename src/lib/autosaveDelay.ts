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
