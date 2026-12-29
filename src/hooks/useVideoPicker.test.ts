import { describe, it, expect, vi, beforeEach } from 'vitest'
import { renderHook, act } from '@testing-library/react'
import type { Editor } from '@tiptap/react'
import { insertMediaNodes } from '../lib/insertMediaNodes'
import { useVideoPicker } from './useVideoPicker'

vi.mock('../lib/tauri', () => ({
  pickVideo: vi.fn(),
}))

vi.mock('../lib/insertMediaNodes', () => ({ insertMediaNodes: vi.fn() }))

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
  convertFileSrc: vi.fn((path: string) => `asset://localhost${path}`),
}))

import * as tauri from '../lib/tauri'
import { convertFileSrc } from '@tauri-apps/api/core'

const mockPickVideo = vi.mocked(tauri.pickVideo)
const mockConvertFileSrc = vi.mocked(convertFileSrc)

const editor = {} as Editor

beforeEach(() => {
  vi.clearAllMocks()
  mockConvertFileSrc.mockImplementation((path: string) => `asset://localhost${path}`)
})

describe('useVideoPicker', () => {
  it('calls pickVideo with entryId and inserts a video node with src + data-media-id', async () => {
    mockPickVideo.mockResolvedValue({ mediaId: 'video-abc', localPath: '/Users/thi/clip.mp4' })

    const { result } = renderHook(() => useVideoPicker())
    await act(async () => {
      await result.current.insertVideo(editor, 'entry-xyz')
    })

    expect(mockPickVideo).toHaveBeenCalledWith('entry-xyz', 'inline')
    expect(mockConvertFileSrc).toHaveBeenCalledWith('/Users/thi/clip.mp4')
    expect(vi.mocked(insertMediaNodes).mock.calls).toEqual([
      [
        editor,
        [{ type: 'video', src: 'asset://localhost/Users/thi/clip.mp4', mediaId: 'video-abc' }],
      ],
    ])
  })
})
