import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { armTimer, autosaveDelay, type TimerRef } from './autosaveDelay'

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

describe('armTimer', () => {
  beforeEach(() => void vi.useFakeTimers())
  afterEach(() => void vi.useRealTimers())

  // What the editor does when it leaves an entry: a set ref is a save still owed.
  const leave = (ref: TimerRef, save: () => void) => {
    if (ref.current) save()
  }

  // A lock clears the key and then closes the editor. The fired timer still looked
  // pending, so stored text was saved again without a key and reported as lost.
  it('owes no save on leave once the timer has fired', () => {
    const ref: TimerRef = { current: null }
    const save = vi.fn()
    armTimer(ref, save, 1500)
    vi.advanceTimersByTime(1500)
    leave(ref, save)
    expect(save).toHaveBeenCalledOnce()
  })

  it('still owes the save on leave before that, once per burst of edits', () => {
    const ref: TimerRef = { current: null }
    const save = vi.fn()
    armTimer(ref, save, 1500)
    vi.advanceTimersByTime(1000)
    armTimer(ref, save, 1500)
    vi.advanceTimersByTime(1000)
    expect(save).not.toHaveBeenCalled()
    leave(ref, save)
    expect(save).toHaveBeenCalledOnce()
  })
})
