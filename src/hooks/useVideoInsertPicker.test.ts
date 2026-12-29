import { describe, it, expect, vi, beforeEach } from 'vitest'
import { renderHook, act } from '@testing-library/react'
import type { Editor } from '@tiptap/react'
import { insertMediaNodes } from '../lib/insertMediaNodes'
import { parseVideoError, useVideoInsertPicker } from './useVideoInsertPicker'
import type { VideoActionResult } from './useVideoInsertPicker'
import * as tauri from '../lib/tauri'

vi.mock('../lib/tauri', async () => {
  const actual = await vi.importActual<typeof import('../lib/tauri')>('../lib/tauri')
  return {
    ...actual,
    pickVideosFromLibrary: vi.fn(),
    pickVideo: vi.fn(),
  }
})

vi.mock('../lib/platform', () => ({
  isWeb: false,
  detectPlatform: vi.fn(() => 'macos' as const),
}))

vi.mock('../lib/insertMediaNodes', () => ({ insertMediaNodes: vi.fn() }))

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
  convertFileSrc: (p: string) => `asset://localhost/${p}`,
}))

const mockPickVideosFromLibrary = vi.mocked(tauri.pickVideosFromLibrary)

const editor = {} as Editor

// `parseVideoError` is load-bearing: the right-split on `:` exists precisely
// because filenames may contain colons. These tests pin that contract.
describe('parseVideoError', () => {
  it('handles a filename that itself contains colons (the right-split case)', () => {
    // The filename `my:video:file.mov` contains two colons; a naive
    // left-split would truncate it. The right-split takes only the trailing
    // max_mb field and treats everything before it as the filename.
    const result = parseVideoError('VIDEO_TOO_LARGE:my:video:file.mov:500')
    expect(result).toEqual({
      kind: 'video-too-large',
      filename: 'my:video:file.mov',
      maxSizeMb: 500,
    })
  })

  it('classifies an unrelated error string as unknown', () => {
    const result = parseVideoError('some other error')
    expect(result).toEqual({ kind: 'unknown', message: 'some other error' })
  })
})

describe('useVideoInsertPicker', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  it('insertInlineFromPhotoLibrary forwards rejected and leaves error null on a partial batch', async () => {
    mockPickVideosFromLibrary.mockResolvedValueOnce({
      saved: [
        { mediaId: 'm1', localPath: '/tmp/a.mp4' },
        { mediaId: 'm2', localPath: '/tmp/b.mp4' },
      ],
      rejected: ['oversized.mp4'],
    })
    const { result } = renderHook(() => useVideoInsertPicker())

    let out: VideoActionResult = { saved: -1, insertedInline: false, rejected: [], error: null }
    await act(async () => {
      out = await result.current.insertInlineFromPhotoLibrary(editor, 'e1')
    })
    expect(out).toEqual({
      saved: 2,
      insertedInline: true,
      rejected: ['oversized.mp4'],
      error: null,
    })
    expect(vi.mocked(insertMediaNodes).mock.calls).toEqual([
      [
        editor,
        [
          { type: 'video', src: 'asset://localhost//tmp/a.mp4', mediaId: 'm1' },
          { type: 'video', src: 'asset://localhost//tmp/b.mp4', mediaId: 'm2' },
        ],
      ],
    ])
  })

  it('insertInlineFromPhotoLibrary maps an all-rejected Err through parseVideoError with rejected: []', async () => {
    mockPickVideosFromLibrary.mockRejectedValueOnce('VIDEO_TOO_LARGE:clip.mp4:100')
    const { result } = renderHook(() => useVideoInsertPicker())

    let out: VideoActionResult = { saved: -1, insertedInline: false, rejected: [], error: null }
    await act(async () => {
      out = await result.current.insertInlineFromPhotoLibrary(editor, 'e1')
    })
    expect(out).toEqual({
      saved: 0,
      insertedInline: false,
      rejected: [],
      error: { kind: 'video-too-large', filename: 'clip.mp4', maxSizeMb: 100 },
    })
    expect(insertMediaNodes).not.toHaveBeenCalled()
  })

  it('attachFromPhotoLibrary returns zero-saved on cancel (empty saved+rejected)', async () => {
    mockPickVideosFromLibrary.mockResolvedValueOnce({ saved: [], rejected: [] })
    const { result } = renderHook(() => useVideoInsertPicker())

    let out: VideoActionResult = { saved: -1, insertedInline: false, rejected: [], error: null }
    await act(async () => {
      out = await result.current.attachFromPhotoLibrary('e1')
    })
    expect(out).toEqual({ saved: 0, insertedInline: false, rejected: [], error: null })
    expect(mockPickVideosFromLibrary).toHaveBeenCalledWith('e1', 'attached')
  })

  it('attachFromPhotoLibrary forwards rejected and leaves error null on a partial batch', async () => {
    mockPickVideosFromLibrary.mockResolvedValueOnce({
      saved: [{ mediaId: 'm1', localPath: '/tmp/a.mp4' }],
      rejected: ['oversized.mp4'],
    })
    const { result } = renderHook(() => useVideoInsertPicker())

    let out: VideoActionResult = { saved: -1, insertedInline: false, rejected: [], error: null }
    await act(async () => {
      out = await result.current.attachFromPhotoLibrary('e1')
    })
    expect(out).toEqual({
      saved: 1,
      insertedInline: false,
      rejected: ['oversized.mp4'],
      error: null,
    })
  })

  it('attachFromPhotoLibrary maps an all-rejected Err through parseVideoError with rejected: []', async () => {
    mockPickVideosFromLibrary.mockRejectedValueOnce('VIDEO_TOO_LARGE:clip.mp4:100')
    const { result } = renderHook(() => useVideoInsertPicker())

    let out: VideoActionResult = { saved: -1, insertedInline: false, rejected: [], error: null }
    await act(async () => {
      out = await result.current.attachFromPhotoLibrary('e1')
    })
    expect(out).toEqual({
      saved: 0,
      insertedInline: false,
      rejected: [],
      error: { kind: 'video-too-large', filename: 'clip.mp4', maxSizeMb: 100 },
    })
  })
})
