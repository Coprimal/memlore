import { describe, expect, it } from 'vitest'
import { autosaveDelay } from './autosaveDelay'

describe('autosaveDelay', () => {
  // A pure trailing debounce never fires while someone types without a pause,
  // so a crash loses everything since their last pause.
  it.each([
    { name: 'no first edit recorded yet', firstEditAt: null, now: 100_000, delay: 1500 },
    { name: 'an edit right after a save', firstEditAt: 100_000, now: 100_000, delay: 1500 },
    { name: 'typing 3 s into the window', firstEditAt: 100_000, now: 103_000, delay: 1500 },
    { name: 'typing 4 s into the window', firstEditAt: 100_000, now: 104_000, delay: 1000 },
    { name: 'at the maximum wait', firstEditAt: 100_000, now: 105_000, delay: 0 },
    { name: 'past the maximum wait', firstEditAt: 100_000, now: 109_000, delay: 0 },
  ])('$name: waits $delay ms', ({ firstEditAt, now, delay }) => {
    expect(autosaveDelay(now, firstEditAt, 1500, 5000)).toBe(delay)
  })
})
