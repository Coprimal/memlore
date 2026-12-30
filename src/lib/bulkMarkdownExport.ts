import type { JSONContent } from '@tiptap/core'

import { buildEntryMarkdown, entryMarkdownFileName } from './entryMarkdownDownload'
import { errMsg } from './errMsg'
import {
  getEntry,
  getEntryContent,
  listMarkdownExportEntries,
  writeMarkdownZip,
  type MarkdownExportEntry,
} from './tauri'
import { snapshotToPmJson } from './yjs'

/** Entries rendered between two yields to the event loop. */
const BATCH_SIZE = 10

/** `name.md`, then `name-2.md`, `name-3.md`, … for the names already taken. */
function uniqueFileName(fileName: string, taken: Set<string>): string {
  const stem = fileName.replace(/\.md$/, '')
  let candidate = fileName
  for (let n = 2; taken.has(candidate); n += 1) candidate = `${stem}-${n}.md`
  taken.add(candidate)
  return candidate
}

function plainTextToDoc(text: string): JSONContent {
  return {
    type: 'doc',
    content: text
      .split('\n')
      .filter((line) => line.trim())
      .map((line) => ({ type: 'paragraph', content: [{ type: 'text', text: line }] })),
  }
}

/** The entry's document, or null when it must be left out of the export. */
async function loadContent(entryId: string): Promise<JSONContent | null> {
  const bytes = await getEntryContent(entryId)
  if (bytes && bytes.length > 0) return snapshotToPmJson(new Uint8Array(bytes))
  // No document: either the entry only has plain text, or it was hidden or
  // trashed after the list was read.
  const live = await getEntry(entryId)
  if (!live || live.is_deleted) return null
  return plainTextToDoc(live.content_text ?? '')
}

async function renderEntry(row: MarkdownExportEntry): Promise<string | null> {
  const content = await loadContent(row.entry.id)
  if (!content) return null
  // TODO(later): media files are not in the zip, only their names. See
  // docs/LATER.md "Bulk Markdown export: media files are not included".
  return buildEntryMarkdown({
    entry: row.entry,
    journal: row.journal,
    tags: row.tags,
    content,
    mediaNames: new Map(row.media),
  })
}

/**
 * Write a zip of Markdown files to `dest`, one per entry, and return how many
 * files it holds. The backend decides which entries are exported
 * (`collect_export_set` in `commands/export.rs`) and refuses while sync catch-up is
 * incomplete. Rejects on any failure, before anything is written unless the
 * write itself fails.
 */
export async function exportMarkdownZip(
  dest: string,
  onProgress: (percent: number) => void,
): Promise<number> {
  const rows = await listMarkdownExportEntries()
  const files: [string, string][] = []
  const taken = new Set<string>()

  for (let start = 0; start < rows.length; start += BATCH_SIZE) {
    const batch = rows.slice(start, start + BATCH_SIZE)
    const rendered = await Promise.all(
      batch.map((row) =>
        renderEntry(row).catch((err: unknown) => {
          const name = entryMarkdownFileName(row.entry.title, row.entry.entry_date)
          throw new Error(`${name}: ${errMsg(err)}`, { cause: err })
        }),
      ),
    )
    batch.forEach(({ entry }, i) => {
      const markdown = rendered[i]
      if (markdown === null) return
      const name = uniqueFileName(entryMarkdownFileName(entry.title, entry.entry_date), taken)
      files.push([name, markdown])
    })
    onProgress(5 + Math.round((85 * (start + batch.length)) / rows.length))
    // Let the UI paint and handle input between batches.
    await new Promise((resolve) => setTimeout(resolve, 0))
  }

  return writeMarkdownZip(dest, files)
}
