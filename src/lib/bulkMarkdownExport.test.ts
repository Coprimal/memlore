import { beforeEach, describe, expect, it, vi } from 'vitest'

const tauriMocks = vi.hoisted(() => ({
  listMarkdownExportEntries: vi.fn(),
  getEntry: vi.fn(),
  getEntryContent: vi.fn(),
  writeMarkdownZip: vi.fn(),
}))
const snapshotMock = vi.hoisted(() => vi.fn())

vi.mock('@tauri-apps/plugin-dialog', () => ({ save: vi.fn() }))
vi.mock('./tauri', () => tauriMocks)
vi.mock('./yjs', () => ({ snapshotToPmJson: snapshotMock }))

import { exportMarkdownZip } from './bulkMarkdownExport'

// 2024-01-15T12:00:00Z: the local calendar day is the 15th in every test timezone.
const MIDDAY = 1_705_320_000

function row(id: string, title: string | null, extra: Record<string, unknown> = {}) {
  return {
    entry: { id, title, entry_date: MIDDAY, emotion: null, is_locked: false, ...extra },
    journal: 'Diary',
    tags: ['work'],
    media: [['m1', 'Beach day.jpg']],
  }
}

function writtenFiles(): [string, string][] {
  return tauriMocks.writeMarkdownZip.mock.calls[0]?.[1] as [string, string][]
}

describe('exportMarkdownZip', () => {
  beforeEach(() => {
    vi.resetAllMocks()
    tauriMocks.getEntryContent.mockResolvedValue([1])
    tauriMocks.writeMarkdownZip.mockImplementation((_dest: string, files: unknown[]) =>
      Promise.resolve(files.length),
    )
    snapshotMock.mockReturnValue({
      type: 'doc',
      content: [
        { type: 'paragraph', content: [{ type: 'text', text: 'Body' }] },
        { type: 'image', attrs: { src: 'asset://x/y.jpg', alt: 'sea', 'data-media-id': 'm1' } },
      ],
    })
  })

  it('writes one Markdown file per entry the backend lists, locked ones included', async () => {
    tauriMocks.listMarkdownExportEntries.mockResolvedValue([
      row('a', 'First'),
      row('b', 'Second', { is_locked: true }),
    ])

    await expect(exportMarkdownZip('/tmp/out.zip', () => {})).resolves.toBe(2)

    expect(tauriMocks.writeMarkdownZip.mock.calls[0]?.[0]).toBe('/tmp/out.zip')
    expect(writtenFiles().map(([name]) => name)).toEqual([
      '2024-01-15-first.md',
      '2024-01-15-second.md',
    ])
    const [, markdown] = writtenFiles()[0]
    expect(markdown).toContain('title: "First"')
    expect(markdown).toContain('tags: ["work"]')
    expect(markdown).toContain('journal: "Diary"')
    expect(markdown).toContain('Body')
    expect(markdown).toContain('![sea](Beach%20day.jpg)')
  })

  it('gives every entry its own file name, also when a title already ends in the suffix', async () => {
    tauriMocks.listMarkdownExportEntries.mockResolvedValue([
      row('a', 'Trip'),
      row('b', 'Trip 2'),
      row('c', 'Trip'),
      row('d', 'trip!'),
      row('e', null),
      row('f', '日記'),
    ])

    await exportMarkdownZip('/tmp/out.zip', () => {})

    expect(writtenFiles().map(([name]) => name)).toEqual([
      '2024-01-15-trip.md',
      '2024-01-15-trip-2.md',
      '2024-01-15-trip-3.md',
      '2024-01-15-trip-4.md',
      '2024-01-15-entry.md',
      '2024-01-15-entry-2.md',
    ])
  })

  it('keeps the plain text of an entry that has no Yjs document', async () => {
    tauriMocks.listMarkdownExportEntries.mockResolvedValue([row('a', 'Old')])
    tauriMocks.getEntryContent.mockResolvedValue(null)
    tauriMocks.getEntry.mockResolvedValue({ is_deleted: false, content_text: 'one\ntwo' })

    await exportMarkdownZip('/tmp/out.zip', () => {})

    expect(writtenFiles()[0][1]).toContain('one\n\ntwo')
  })

  it.each([
    ['hidden', null],
    ['trashed', { is_deleted: true, content_text: 'secret' }],
  ])('leaves out an entry that was %s while the export ran', async (_state, live) => {
    tauriMocks.listMarkdownExportEntries.mockResolvedValue([row('a', 'Gone'), row('b', 'Kept')])
    tauriMocks.getEntryContent.mockImplementation((id: string) =>
      Promise.resolve(id === 'a' ? null : [1]),
    )
    tauriMocks.getEntry.mockResolvedValue(live)

    await expect(exportMarkdownZip('/tmp/out.zip', () => {})).resolves.toBe(1)
    expect(writtenFiles().map(([name]) => name)).toEqual(['2024-01-15-kept.md'])
  })

  it('rejects with the catch-up sentinel unchanged and reads no entry', async () => {
    const sentinel = 'SYNC_CATCHUP_INCOMPLETE: pulled=0 total=0'
    tauriMocks.listMarkdownExportEntries.mockRejectedValue(sentinel)
    await expect(exportMarkdownZip('/tmp/out.zip', () => {})).rejects.toBe(sentinel)
    expect(tauriMocks.getEntryContent).not.toHaveBeenCalled()
    expect(tauriMocks.writeMarkdownZip).not.toHaveBeenCalled()
  })

  it('rejects and writes nothing when one entry cannot be rendered', async () => {
    tauriMocks.listMarkdownExportEntries.mockResolvedValue([row('a', 'Good'), row('b', 'Broken')])
    snapshotMock.mockReturnValueOnce({ type: 'doc', content: [] }).mockImplementationOnce(() => {
      throw new Error('bad update')
    })
    await expect(exportMarkdownZip('/tmp/out.zip', () => {})).rejects.toThrow(
      '2024-01-15-broken.md: bad update',
    )
    expect(tauriMocks.writeMarkdownZip).not.toHaveBeenCalled()
  })
})
