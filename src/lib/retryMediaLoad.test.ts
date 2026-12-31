import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { retryMediaLoad } from './retryMediaLoad'

/** A `<video>` whose load only counts; `readyState` and `paused` are set by the test. */
function fakeVideo() {
  const video = document.createElement('video')
  const state = { readyState: 0, paused: true }
  Object.defineProperty(video, 'readyState', { get: () => state.readyState })
  Object.defineProperty(video, 'paused', { get: () => state.paused })
  const load = vi.spyOn(video, 'load').mockImplementation(() => {
    state.paused = true
    video.dispatchEvent(new Event('loadstart'))
  })
  const play = vi.spyOn(video, 'play').mockResolvedValue()
  return { video, state, load, play, fail: () => video.dispatchEvent(new Event('error')) }
}

describe('retryMediaLoad', () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  it('gives up only after three more loads failed', () => {
    const { video, load, fail } = fakeVideo()
    const onGiveUp = vi.fn()
    retryMediaLoad(video, onGiveUp)

    fail()
    fail()
    fail()
    expect(load).toHaveBeenCalledTimes(3)
    expect(onGiveUp).not.toHaveBeenCalled()

    fail()
    expect(load).toHaveBeenCalledTimes(3)
    expect(onGiveUp).toHaveBeenCalledTimes(1)
  })

  it('loads a stuck source again and leaves a loaded one alone', () => {
    const { video, state, load } = fakeVideo()
    const onGiveUp = vi.fn()
    retryMediaLoad(video, onGiveUp)

    vi.advanceTimersByTime(2000)
    expect(load).toHaveBeenCalledTimes(1)
    state.readyState = 1
    vi.advanceTimersByTime(60_000)
    expect(load).toHaveBeenCalledTimes(1)
    expect(onGiveUp).not.toHaveBeenCalled()
  })

  it('gives up when the last load gets stuck without an error', () => {
    const { video, load } = fakeVideo()
    const onGiveUp = vi.fn()
    retryMediaLoad(video, onGiveUp)

    vi.advanceTimersByTime(19_999)
    expect(load).toHaveBeenCalledTimes(3)
    expect(onGiveUp).not.toHaveBeenCalled()

    vi.advanceTimersByTime(100_000)
    expect(load).toHaveBeenCalledTimes(3)
    expect(onGiveUp).toHaveBeenCalledTimes(1)
  })

  it('plays again when the user had pressed play', () => {
    const { video, state, play, fail } = fakeVideo()
    retryMediaLoad(video)

    state.paused = false
    fail()
    expect(play).toHaveBeenCalledTimes(1)
  })

  it('keeps the speed and the position that a load resets', () => {
    const { video, load, fail } = fakeVideo()
    const state = { currentTime: 12, playbackRate: 1.5 }
    for (const key of ['currentTime', 'playbackRate'] as const) {
      Object.defineProperty(video, key, {
        get: () => state[key],
        set: (value: number) => {
          state[key] = value
        },
      })
    }
    load.mockImplementation(() => {
      state.currentTime = 0
      state.playbackRate = 1
    })
    retryMediaLoad(video)

    fail()
    expect(load).toHaveBeenCalledTimes(1)
    expect(state).toEqual({ currentTime: 12, playbackRate: 1.5 })
  })

  it('does not restart a video that breaks while it plays', () => {
    const { video, state, load, fail } = fakeVideo()
    const onGiveUp = vi.fn()
    retryMediaLoad(video, onGiveUp)

    state.readyState = 4
    fail()
    expect(load).not.toHaveBeenCalled()
    expect(onGiveUp).toHaveBeenCalledTimes(1)
  })

  it('does nothing after the clean-up', () => {
    const { video, load, fail } = fakeVideo()
    retryMediaLoad(video)()

    fail()
    vi.advanceTimersByTime(60_000)
    expect(load).not.toHaveBeenCalled()
  })
})
