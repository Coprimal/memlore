import { beforeEach, expect, it, vi } from 'vitest'
import { downloadDir, homeDir } from '@tauri-apps/api/path'
import { isLinux } from './platform'
import { saveDialogPath } from './saveDialogPath'
import { getBundleType } from './tauri'

vi.mock('@tauri-apps/api/path', () => ({ downloadDir: vi.fn(), homeDir: vi.fn() }))
vi.mock('./platform', () => ({ isLinux: vi.fn() }))
vi.mock('./tauri', () => ({ getBundleType: vi.fn() }))

beforeEach(() => {
  vi.resetAllMocks()
  vi.mocked(isLinux).mockReturnValue(true)
  vi.mocked(getBundleType).mockResolvedValue('appimage')
  vi.mocked(downloadDir).mockResolvedValue('/home/me/Downloads')
  vi.mocked(homeDir).mockResolvedValue('/home/me')
})

// A bare name opens the dialog in the AppImage's read-only mount, where the sheet with the 24
// recovery words could not be saved.
it('starts in Downloads in the AppImage', async () => {
  expect(await saveDialogPath('sheet.pdf')).toBe('/home/me/Downloads/sheet.pdf')
  expect(await saveDialogPath('a/b.pdf')).toBe('/home/me/Downloads/a_b.pdf')
})

it('starts in the home folder when the system names no Downloads', async () => {
  vi.mocked(downloadDir).mockRejectedValue('unknown path')
  expect(await saveDialogPath('sheet.pdf')).toBe('/home/me/sheet.pdf')
})

it('still offers the name when no folder or package type can be read', async () => {
  vi.spyOn(console, 'warn').mockImplementation(() => {})
  vi.mocked(getBundleType).mockRejectedValue('not allowed')
  expect(await saveDialogPath('sheet.pdf')).toBe('sheet.pdf')
})

it('leaves the name alone in the .deb, and asks nothing on other systems', async () => {
  vi.mocked(getBundleType).mockResolvedValue('deb')
  expect(await saveDialogPath('a/b.pdf')).toBe('a/b.pdf')
  vi.mocked(getBundleType).mockClear()
  vi.mocked(isLinux).mockReturnValue(false)
  expect(await saveDialogPath('a/b.pdf')).toBe('a/b.pdf')
  expect(getBundleType).not.toHaveBeenCalled()
  expect(downloadDir).not.toHaveBeenCalled()
})
