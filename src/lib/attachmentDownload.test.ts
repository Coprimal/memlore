import { beforeEach, expect, it, vi } from 'vitest'
import { save } from '@tauri-apps/plugin-dialog'
import { downloadAttachment } from './attachmentDownload'
import { isWindows } from './platform'
import { exportMediaToPath, type MediaRow } from './tauri'

vi.mock('@tauri-apps/plugin-dialog', () => ({ save: vi.fn() }))
vi.mock('../components/media/mediaCache', () => ({
  ensureMediaCached: vi.fn(() => Promise.resolve('/media/a')),
}))
vi.mock('./platform', () => ({ isWeb: false, isWindows: vi.fn() }))
vi.mock('./tauri', () => ({ exportMediaToPath: vi.fn(), readMediaBytes: vi.fn() }))

const row = (file_name: string) => ({ id: 'm1', file_name }) as MediaRow

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(save).mockResolvedValue('C:\\Users\\x\\a')
})

// `windows_dest_extension_must_match_the_stored_file` (commands/media.rs) is the
// other half: the backend compares the chosen extension with the same clean name.
it.each([
  ['report.pdf', 'report.pdf', 'pdf'],
  ['report.pdf?', 'report.pdf_', 'pdf_'],
  ['a: b/c\\d.txt. ', 'a_ b_c_d.txt', 'txt'],
  ['LICENSE', 'LICENSE', undefined],
  ['...', '_', undefined],
])('offers a name Windows accepts for %s', async (stored, offered, extension) => {
  vi.mocked(isWindows).mockReturnValue(true)
  expect(await downloadAttachment(row(stored))).toBe('saved')
  const options = vi.mocked(save).mock.calls[0]![0]!
  expect(options.defaultPath).toBe(offered)
  expect(options.filters?.[0]?.extensions).toEqual(extension && [extension])
  expect(exportMediaToPath).toHaveBeenCalledWith('m1', 'C:\\Users\\x\\a')
})
