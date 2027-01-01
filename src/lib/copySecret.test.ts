import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { copySecret } from './copySecret'
import { isWindows } from './platform'
import { copyWithoutHistory } from './tauri'

vi.mock('./platform', () => ({ isWindows: vi.fn() }))
vi.mock('./tauri', () => ({ copyWithoutHistory: vi.fn() }))

const writeText = vi.fn()

beforeEach(() => {
  vi.stubGlobal('navigator', { clipboard: { writeText } })
})

afterEach(() => {
  vi.unstubAllGlobals()
  vi.resetAllMocks()
})

describe('copySecret', () => {
  it('never lets the page copy on Windows, also when the app cannot', async () => {
    vi.mocked(isWindows).mockReturnValue(true)
    vi.mocked(copyWithoutHistory).mockRejectedValue('clipboard: busy')

    await expect(copySecret('one two')).rejects.toBe('clipboard: busy')
    expect(copyWithoutHistory).toHaveBeenCalledWith('one two')
    expect(writeText).not.toHaveBeenCalled()
  })

  it("is the page's own copy everywhere else", async () => {
    vi.mocked(isWindows).mockReturnValue(false)

    await copySecret('one two')
    expect(writeText).toHaveBeenCalledWith('one two')
    expect(copyWithoutHistory).not.toHaveBeenCalled()
  })
})
