import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { freeOnceRemoved, playOnceLoaded, reloadInPlace, watchVideoLoad } from './linuxMediaLoad'

/** A `<video>` in the page; `readyState` and `paused` are set by the test. */
function fakeVideo() {
  const video = document.createElement('video')
  const state = { readyState: 0, paused: true }
  Object.defineProperty(video, 'readyState', { get: () => state.readyState })
  Object.defineProperty(video, 'paused', { get: () => state.paused })
  const load = vi.spyOn(video, 'load').mockImplementation(() => {})
  const play = vi.spyOn(video, 'play').mockResolvedValue()
  video.src = 'blob:clip'
  document.body.append(video)
  const fire = (event: string) => video.dispatchEvent(new Event(event))
  return { video, state, load, play, fire }
}

const clip = new Blob(['clip'], { type: 'video/mp4' })
const dataUrl = 'data:video/mp4;base64,Y2xpcA=='
/** Lets the `FileReader` finish. */
const read = () => vi.advanceTimersByTimeAsync(50)

describe('linuxMediaLoad', () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })
  afterEach(() => {
    vi.useRealTimers()
    document.body.replaceChildren()
  })

  it.each(['error', 'stall'])('loads a video as a data URL after an %s', async (how) => {
    const { video, state, load, fire } = fakeVideo()
    const onGiveUp = vi.fn()
    watchVideoLoad(video, clip, onGiveUp)

    if (how === 'error') fire('error')
    else vi.advanceTimersByTime(2000)
    await read()
    expect(video.src).toBe(dataUrl)
    // `load()` would turn the ring buffer on for the next source.
    expect(load).not.toHaveBeenCalled()

    state.readyState = 1
    vi.advanceTimersByTime(60_000)
    expect(onGiveUp).not.toHaveBeenCalled()
  })

  it.each(['error', 'stall'])('gives up once after a second %s', async (how) => {
    const { video, fire } = fakeVideo()
    const onGiveUp = vi.fn()
    watchVideoLoad(video, clip, onGiveUp)
    fire('error')
    await read()
    expect(onGiveUp).not.toHaveBeenCalled()

    if (how === 'error') fire('error')
    else vi.advanceTimersByTime(15_000)
    vi.advanceTimersByTime(60_000)
    expect(onGiveUp).toHaveBeenCalledTimes(1)
  })

  it('gives up at once on a file too large for a data URL', () => {
    const { video, fire } = fakeVideo()
    const onGiveUp = vi.fn()
    const large = new Blob(['clip'])
    Object.defineProperty(large, 'size', { value: 60_000_000 })
    watchVideoLoad(video, large, onGiveUp)
    fire('error')
    expect(onGiveUp).toHaveBeenCalledTimes(1)
  })

  it('still gives up on a video that came through late and then breaks', async () => {
    const { video, state, fire } = fakeVideo()
    const onGiveUp = vi.fn()
    watchVideoLoad(video, clip, onGiveUp)
    vi.advanceTimersByTime(2000)
    state.readyState = 1
    await read()
    expect(video.src).toBe('blob:clip')
    expect(onGiveUp).not.toHaveBeenCalled()

    fire('error')
    expect(onGiveUp).toHaveBeenCalledTimes(1)
  })

  it('leaves a loaded video alone and gives up when it breaks while playing', () => {
    const { video, state, fire } = fakeVideo()
    const onGiveUp = vi.fn()
    watchVideoLoad(video, clip, onGiveUp)

    state.readyState = 4
    vi.advanceTimersByTime(60_000)
    expect(onGiveUp).not.toHaveBeenCalled()
    fire('error')
    expect(video.src).toBe('blob:clip')
    expect(onGiveUp).toHaveBeenCalledTimes(1)
  })

  it('keeps the speed and the position that a new source resets', () => {
    const { video } = fakeVideo()
    const state = { currentTime: 12, playbackRate: 1.5 }
    for (const key of ['currentTime', 'playbackRate'] as const) {
      Object.defineProperty(video, key, {
        get: () => state[key],
        set: (value: number) => {
          state[key] = value
        },
      })
    }
    vi.spyOn(video, 'src', 'set').mockImplementation(() => {
      state.currentTime = 0
      state.playbackRate = 1
    })
    reloadInPlace(video)
    expect(state).toEqual({ currentTime: 12, playbackRate: 1.5 })
  })

  it.each(['error', 'stall'])('play fails instead of waiting for good on an %s', async (how) => {
    const { video, play, fire } = fakeVideo()
    const played = expect(playOnceLoaded(video)).rejects.toThrow()
    if (how === 'error') fire('error')
    else vi.advanceTimersByTime(15_000)
    await played
    expect(play).not.toHaveBeenCalled()
  })

  it('plays on after a reload, but only once the metadata has loaded', async () => {
    const { video, state, play, fire } = fakeVideo()
    state.paused = false
    reloadInPlace(video)
    await read()
    expect(play).not.toHaveBeenCalled()

    fire('loadedmetadata')
    await read()
    expect(play).toHaveBeenCalledTimes(1)
  })

  it('does nothing after the clean-up while the video is still in the page', async () => {
    const { video, load, fire } = fakeVideo()
    const onGiveUp = vi.fn()
    watchVideoLoad(video, clip, onGiveUp)()

    fire('error')
    await read()
    vi.advanceTimersByTime(60_000)
    expect(video.src).toBe('blob:clip')
    expect(load).not.toHaveBeenCalled()
    expect(onGiveUp).not.toHaveBeenCalled()
  })

  it('drops the source of an element that left the page', () => {
    const { video, load } = fakeVideo()
    freeOnceRemoved(video)
    video.remove()

    vi.advanceTimersByTime(0)
    expect(load).toHaveBeenCalledTimes(1)
    expect(video.hasAttribute('src')).toBe(false)
  })
})
