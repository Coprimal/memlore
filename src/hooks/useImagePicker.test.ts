import { describe, it, expect, vi, beforeEach } from 'vitest'
import { renderHook, act } from '@testing-library/react'
import type { Editor } from '@tiptap/react'
import { insertMediaNodes } from '../lib/insertMediaNodes'
import { useImagePicker } from './useImagePicker'
import type { ImageActionResult } from './useImageInsertPicker'

// Mock tauri.ts
vi.mock('../lib/tauri', () => ({
  pickImage: vi.fn(),
}))

vi.mock('../lib/insertMediaNodes', () => ({ insertMediaNodes: vi.fn() }))

// Mock @tauri-apps/api/core
vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
  convertFileSrc: vi.fn((path: string) => `asset://localhost${path}`),
}))

import * as tauri from '../lib/tauri'
import { convertFileSrc } from '@tauri-apps/api/core'

const mockPickImage = vi.mocked(tauri.pickImage)
const mockConvertFileSrc = vi.mocked(convertFileSrc)

const editor = {} as Editor

beforeEach(() => {
  vi.clearAllMocks()
  mockConvertFileSrc.mockImplementation((path: string) => `asset://localhost${path}`)
})

describe('useImagePicker — pickInlineImage', () => {
  it('pickInlineImage inserts the image with its src and media id', async () => {
    mockPickImage.mockResolvedValue({ mediaId: 'media-abc', localPath: '/Users/thi/photo.png' })

    const { result } = renderHook(() => useImagePicker())
    let out: ImageActionResult = {} as ImageActionResult
    await act(async () => {
      out = await result.current.pickInlineImage(editor, 'entry-xyz')
    })

    expect(mockPickImage).toHaveBeenCalledWith('entry-xyz', 'inline')
    expect(mockConvertFileSrc).toHaveBeenCalledWith('/Users/thi/photo.png')
    expect(vi.mocked(insertMediaNodes).mock.calls).toEqual([
      [
        editor,
        [{ type: 'image', src: 'asset://localhost/Users/thi/photo.png', mediaId: 'media-abc' }],
      ],
    ])
    expect(out).toEqual({ saved: 1, insertedInline: true, error: null })
  })
})

describe('useImagePicker — pickAttachedImage', () => {
  it('pickAttachedImage surfaces a typed error when pickImage throws', async () => {
    mockPickImage.mockRejectedValue('IMAGE_TOO_LARGE:9999:1048576:cannot compress')

    const { result } = renderHook(() => useImagePicker())
    let out: ImageActionResult = {} as ImageActionResult
    await act(async () => {
      out = await result.current.pickAttachedImage('entry-123')
    })

    expect(out).toEqual({
      saved: 0,
      insertedInline: false,
      error: { kind: 'image-too-large', actualBytes: 9999, limitBytes: 1048576 },
    })
    expect(mockPickImage).toHaveBeenCalledWith('entry-123', 'attached')
  })
})
