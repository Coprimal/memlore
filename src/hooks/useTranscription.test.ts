import { act, renderHook } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

type ProgressHandler = (event: { payload: { jobId: string; progress: number } }) => void
const handlers = new Set<ProgressHandler>()

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (_name: string, handler: ProgressHandler) => {
    handlers.add(handler)
    return () => handlers.delete(handler)
  }),
}))
vi.mock('../lib/tauri', () => ({
  SPEECH_TRANSCRIBE_PROGRESS_EVENT: 'speech:transcribe-progress',
  transcribeMedia: vi.fn(),
  cancelTranscription: vi.fn(),
  resolveMedia: vi.fn(),
}))

import { cancelTranscription, resolveMedia, transcribeMedia } from '../lib/tauri'
import { useTranscription } from './useTranscription'

const mockTranscribe = vi.mocked(transcribeMedia)
const mockCancel = vi.mocked(cancelTranscription)
const mockResolve = vi.mocked(resolveMedia)

const flush = (ms = 0) => act(() => vi.advanceTimersByTimeAsync(ms))
const emit = (jobId: string, progress: number) =>
  act(() => handlers.forEach((handler) => handler({ payload: { jobId, progress } })))

async function startJob(language = 'vi') {
  const hook = renderHook(() => useTranscription('memo'))
  act(() => hook.result.current.start(language))
  await flush()
  return hook
}

beforeEach(() => {
  vi.useFakeTimers()
  handlers.clear()
  mockTranscribe.mockReset()
  mockCancel.mockReset().mockResolvedValue(undefined)
  mockResolve.mockReset()
})

afterEach(() => {
  vi.useRealTimers()
})

describe('useTranscription', () => {
  it('ignores the result and the progress of a job that was replaced', async () => {
    const results: ((paragraphs: string[]) => void)[] = []
    mockTranscribe.mockImplementation(() => new Promise((resolve) => results.push(resolve)))
    const { result } = await startJob('vi')
    const oldJob = mockTranscribe.mock.calls[0][0]

    act(() => result.current.start('en'))
    await flush()
    const newJob = mockTranscribe.mock.calls[1][0]
    expect(newJob).not.toBe(oldJob)
    expect(mockCancel.mock.calls).toEqual([[oldJob]])

    emit(newJob, 0.2)
    emit(oldJob, 0.9)
    results[0](['old'])
    await flush()
    expect(result.current.state).toEqual({ phase: 'running', progress: 0.2 })

    results[1](['new', 'text'])
    await flush()
    expect(result.current.state).toEqual({ phase: 'done', text: 'new\n\ntext' })
    expect(handlers.size).toBe(0)
  })

  it('waits for the slot of a cancelled job, but not forever', async () => {
    mockTranscribe.mockRejectedValueOnce('speech_busy').mockResolvedValueOnce(['text'])
    const { result } = await startJob()
    expect(result.current.state).toEqual({ phase: 'running', progress: 0 })
    await flush(1000)
    expect(result.current.state).toEqual({ phase: 'done', text: 'text' })

    mockTranscribe.mockRejectedValue('speech_busy')
    act(() => result.current.start('vi'))
    await flush(10_000)
    expect(result.current.state).toEqual({ phase: 'error', code: 'speech_busy' })
  })

  it('downloads a memo that is only in the cloud, and starts nothing after a cancel', async () => {
    let fetched = () => {}
    mockResolve.mockImplementation(
      () => new Promise((resolve) => (fetched = () => resolve('/memo.wav'))),
    )
    mockTranscribe.mockRejectedValueOnce('speech_media_not_local').mockResolvedValue(['text'])
    const first = await startJob()
    expect(first.result.current.state).toEqual({ phase: 'fetching' })
    fetched()
    await flush()
    expect(first.result.current.state).toEqual({ phase: 'done', text: 'text' })

    mockTranscribe.mockReset().mockRejectedValue('speech_media_not_local')
    const second = await startJob()
    second.unmount()
    fetched()
    await flush(1000)
    expect(mockTranscribe).toHaveBeenCalledTimes(1)
    expect(handlers.size).toBe(0)
  })
})
