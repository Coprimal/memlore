import { ensureMediaCached } from '../components/media/mediaCache'
import { isWeb } from './platform'
import { exportMediaToPath, readMediaBytes, type MediaRow } from './tauri'

export type DownloadResult = 'saved' | 'cancelled' | 'missing' | 'error'

/** What to tell the user after a download, as a key of the `editor` texts. */
export const DOWNLOAD_FAILURES: Partial<Record<DownloadResult, string>> = {
  missing: 'file_viewer.download_missing',
  error: 'file_viewer.download_error',
}

/** Long enough to read them. */
export const DOWNLOAD_FAILURE_TOAST_MS = 6000

/**
 * Save a non-media attachment. On desktop the backend opens the OS "Save As…"
 * dialog and copies the decrypted bytes to the path the user picks there; the
 * file is downloaded from the cloud first if the row is not yet cached locally
 * (mirrors the auto-DL policy MediaAttachment uses for inline media). Web reads the decrypted
 * bytes and hands them to the browser as a download.
 *
 * Returns:
 * - `'saved'` — file written to disk (web: download handed to the browser).
 * - `'cancelled'` — user dismissed the Save dialog (desktop only).
 * - `'missing'` — the file is not on this device and could not be fetched (desktop only).
 * - `'error'` — the copy failed (web: or the bytes could not be read).
 */
export async function downloadAttachment(media: MediaRow): Promise<DownloadResult> {
  try {
    if (isWeb) {
      // `read_media_bytes` downloads, verifies and caches on its own, so
      // `ensureMediaCached` would only read the file a second time.
      const bytes = await readMediaBytes(media.id)
      const type = media.file_type || 'application/octet-stream'
      downloadBlob(new Blob([bytes], { type }), media.file_name)
      return 'saved'
    }

    // Ensure the file is on disk before opening the save dialog so the
    // user does not see the dialog open against an empty source. The
    // call is idempotent + deduped at the cache layer.
    const cached = await ensureMediaCached(media.id, false)
    if (!cached) return 'missing'

    return (await exportMediaToPath(media.id)) ? 'saved' : 'cancelled'
  } catch (err) {
    console.error('downloadAttachment failed', err)
    return 'error'
  }
}

function downloadBlob(blob: Blob, fileName: string): void {
  const url = URL.createObjectURL(blob)
  const anchor = document.createElement('a')
  anchor.href = url
  anchor.download = fileName
  document.body.appendChild(anchor)
  try {
    anchor.click()
  } finally {
    anchor.remove()
    // Deferred: Safari and Firefox can drop the download when the URL is
    // revoked in the same tick as the click.
    setTimeout(() => URL.revokeObjectURL(url), 0)
  }
}
