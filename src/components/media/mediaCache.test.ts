import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import {
  _resetMediaCacheForTests,
  HeicPreviewError,
  invalidateMediaCache,
  resolveCachedMedia,
} from './mediaCache'
import { readDisplayMediaBytes } from '../../lib/tauri'

vi.mock('../../lib/platform', () => ({ osTraits: { os: 'linux' } }))
vi.mock('../../lib/tauri', () => ({
  getMediaStatus: vi.fn(async (mediaId: string) => ({
    mediaId,
    fileType: 'image/heic',
    cachedLocally: true,
    localPath: '/media/photo.heic',
    thumbnailPath: null,
  })),
  readDisplayMediaBytes: vi.fn(),
}))

const read = vi.mocked(readDisplayMediaBytes)

beforeEach(() => {
  vi.useFakeTimers()
})

afterEach(() => {
  vi.useRealTimers()
  vi.clearAllMocks()
  _resetMediaCacheForTests()
})

it('does not ask again for a HEIC preview that just failed', async () => {
  read.mockRejectedValue('heic_undecodable')
  const resolve = (useThumbnail: boolean) =>
    expect(resolveCachedMedia('photo', useThumbnail)).rejects.toBeInstanceOf(HeicPreviewError)

  await resolve(false)
  await resolve(false)
  await resolve(true)
  expect(read).toHaveBeenCalledTimes(1)

  invalidateMediaCache('photo')
  await resolve(false)
  expect(read).toHaveBeenCalledTimes(2)

  vi.advanceTimersByTime(30_000)
  await resolve(false)
  expect(read).toHaveBeenCalledTimes(3)
})

it('asks again after an error that is not about HEIC, such as a locked vault', async () => {
  read.mockRejectedValue('Encryption key is not available')

  for (let i = 0; i < 2; i++) {
    await expect(resolveCachedMedia('photo', false)).rejects.toBe('Encryption key is not available')
  }

  expect(read).toHaveBeenCalledTimes(2)
})
