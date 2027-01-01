import { act, renderHook } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

// Mock the tauri wrappers so we never hit real IPC.
vi.mock('../lib/tauri', () => ({
  startRecording: vi.fn(),
  stopRecording: vi.fn(),
  saveAudioMemo: vi.fn(),
  readAudioMemoBytes: vi.fn(),
  discardAudioMemo: vi.fn(),
}))

import {
  discardAudioMemo,
  readAudioMemoBytes,
  saveAudioMemo,
  startRecording,
  stopRecording,
} from '../lib/tauri'
import { useAudioRecorder } from './useAudioRecorder'

const mockStart = vi.mocked(startRecording)
const mockStop = vi.mocked(stopRecording)
const mockSave = vi.mocked(saveAudioMemo)
const mockRead = vi.mocked(readAudioMemoBytes)
const mockDiscard = vi.mocked(discardAudioMemo)

// jsdom doesn't implement URL.createObjectURL/revokeObjectURL — stub both.
beforeEach(() => {
  vi.useFakeTimers()
  mockStart.mockReset()
  mockStop.mockReset()
  mockSave.mockReset()
  mockRead.mockReset()
  mockDiscard.mockReset()

  // Default: read returns minimal WAV bytes, discard succeeds silently.
  mockRead.mockResolvedValue([82, 73, 70, 70])
  mockDiscard.mockResolvedValue(undefined)

  // URL.createObjectURL is not implemented in jsdom.
  global.URL.createObjectURL = vi.fn(() => 'blob:mock-url')
  global.URL.revokeObjectURL = vi.fn()
})

afterEach(() => {
  vi.useRealTimers()
})

describe('useAudioRecorder', () => {
  it('save transitions preview → saving → idle and calls onDone', async () => {
    mockStart.mockResolvedValue('session-1')
    mockStop.mockResolvedValue({ tempPath: '/tmp/memo.wav', durationSeconds: 5.0 })
    mockSave.mockResolvedValue({ mediaId: 'media-123', localPath: '/app/media/memo.wav' })

    const onDone = vi.fn()
    const { result } = renderHook(() => useAudioRecorder())

    await act(async () => {
      result.current.start()
    })
    await act(async () => {
      result.current.stop()
    })
    await act(async () => {
      result.current.save('entry-1', onDone)
    })

    expect(mockSave).toHaveBeenCalledWith('entry-1', '/tmp/memo.wav', 5.0)
    expect(onDone).toHaveBeenCalledWith({ mediaId: 'media-123', localPath: '/app/media/memo.wav' })
    expect(result.current.state).toBe('idle')
    expect(result.current.elapsed).toBe(0)
    expect(result.current.previewUrl).toBeNull()
  })

  it('discard deletes temp file and returns to idle', async () => {
    mockStart.mockResolvedValue('session-1')
    mockStop.mockResolvedValue({ tempPath: '/tmp/memo.wav', durationSeconds: 5.0 })

    const { result } = renderHook(() => useAudioRecorder())

    await act(async () => {
      result.current.start()
    })
    await act(async () => {
      result.current.stop()
    })
    expect(result.current.state).toBe('preview')

    await act(async () => {
      result.current.discard()
    })

    expect(mockDiscard).toHaveBeenCalledWith('/tmp/memo.wav')
    expect(result.current.state).toBe('idle')
    expect(result.current.previewUrl).toBeNull()
  })

  it('transitions to error state if startRecording rejects', async () => {
    mockStart.mockRejectedValue(new Error('Mic denied'))
    const { result } = renderHook(() => useAudioRecorder())

    await act(async () => {
      result.current.start()
    })

    expect(result.current.state).toBe('error')
    expect(result.current.error).toMatch(/Mic denied/)
  })

  // macOS asks for the microphone, for as long as the user takes to answer.
  it.each([
    { answer: 'allowed', next: 'recording' },
    { answer: 'refused', next: 'error' },
  ])('is starting until the start is $answer', async ({ answer, next }) => {
    let settle = () => {}
    mockStop.mockResolvedValue({ tempPath: '/tmp/memo.wav', durationSeconds: 0.1 })
    mockStart.mockReturnValue(
      new Promise((resolve, reject) => {
        settle = () => (answer === 'allowed' ? resolve('session-1') : reject('refused'))
      }),
    )
    const { result } = renderHook(() => useAudioRecorder())
    act(() => result.current.start())
    expect(result.current.state).toBe('starting')
    act(() => result.current.start())
    expect(mockStart).toHaveBeenCalledTimes(1)
    expect(result.current.state).toBe('starting')

    await act(async () => settle())
    expect(result.current.state).toBe(next)
  })

  it('keeps the take after a second click on stop', async () => {
    mockStart.mockResolvedValue('session-1')
    mockStop
      .mockResolvedValueOnce({ tempPath: '/tmp/memo.wav', durationSeconds: 5.0 })
      .mockRejectedValue('No recording in progress')
    const { result } = renderHook(() => useAudioRecorder())
    await act(async () => {
      result.current.start()
    })
    await act(async () => {
      result.current.stop()
      result.current.stop()
    })

    expect(mockStop).toHaveBeenCalledTimes(1)
    expect(result.current.state).toBe('preview')
  })

  // Each way out of the dialog: the microphone is released and no WAV stays behind.
  it('discards the take when it unmounts while recording', async () => {
    mockStart.mockResolvedValue('session-1')
    mockStop.mockResolvedValue({ tempPath: '/tmp/memo.wav', durationSeconds: 5.0 })
    const { result, unmount } = renderHook(() => useAudioRecorder())
    await act(async () => {
      result.current.start()
    })

    unmount()
    await act(async () => {})

    expect(mockStop).toHaveBeenCalledWith('session-1')
    expect(mockDiscard).toHaveBeenCalledWith('/tmp/memo.wav')
  })

  it('ends a recording that starts only after the unmount', async () => {
    let started = (_id: string) => {}
    mockStart.mockReturnValue(new Promise((resolve) => (started = resolve)))
    mockStop.mockResolvedValue({ tempPath: '/tmp/memo.wav', durationSeconds: 0.1 })
    const { result, unmount } = renderHook(() => useAudioRecorder())
    act(() => {
      result.current.start()
      result.current.start()
    })
    expect(mockStart).toHaveBeenCalledTimes(1)

    unmount()
    await act(async () => started('session-1'))

    expect(mockStop).toHaveBeenCalledWith('session-1')
    expect(mockDiscard).toHaveBeenCalledWith('/tmp/memo.wav')
  })

  it('discards the take when it unmounts before the stop has answered', async () => {
    let stopped = (_take: { tempPath: string; durationSeconds: number }) => {}
    mockStart.mockResolvedValue('session-1')
    mockStop.mockReturnValue(new Promise((resolve) => (stopped = resolve)))
    const { result, unmount } = renderHook(() => useAudioRecorder())
    await act(async () => {
      result.current.start()
    })
    act(() => result.current.stop())

    unmount()
    await act(async () => stopped({ tempPath: '/tmp/memo.wav', durationSeconds: 5.0 }))

    expect(mockStop).toHaveBeenCalledTimes(1)
    expect(mockDiscard).toHaveBeenCalledWith('/tmp/memo.wav')
    expect(mockRead).not.toHaveBeenCalled()
  })

  it('leaves the file to a save that is still running, and discards it if that fails', async () => {
    let fail = (_reason: Error) => {}
    mockStart.mockResolvedValue('session-1')
    mockStop.mockResolvedValue({ tempPath: '/tmp/memo.wav', durationSeconds: 5.0 })
    mockSave.mockReturnValue(new Promise((_resolve, reject) => (fail = reject)))
    const { result, unmount } = renderHook(() => useAudioRecorder())
    await act(async () => {
      result.current.start()
    })
    await act(async () => {
      result.current.stop()
    })
    act(() => result.current.save('entry-1', vi.fn()))

    unmount()
    expect(mockDiscard).not.toHaveBeenCalled()
    await act(async () => fail(new Error('gone')))
    expect(mockDiscard).toHaveBeenCalledWith('/tmp/memo.wav')
  })
})
