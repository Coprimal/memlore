import { downloadDir, homeDir } from '@tauri-apps/api/path'
import { isLinux } from './platform'
import { getBundleType } from './tauri'

/**
 * The `defaultPath` of a save dialog that suggests `fileName`.
 *
 * With a bare name the dialog starts in the working directory. That is the read-only mount of
 * the app itself in the Linux AppImage, where nothing can be saved, so there it starts in
 * Downloads (the home folder when the system names no Downloads). Everywhere else the name is
 * returned as it is.
 */
export async function saveDialogPath(fileName: string): Promise<string> {
  if (!isLinux()) return fileName
  try {
    if ((await getBundleType()) !== 'appimage') return fileName
    const dir = await downloadDir().catch(() => homeDir())
    // A "/" in a stored attachment name would name a folder that does not exist.
    return `${dir}/${fileName.replaceAll('/', '_')}`
  } catch (err) {
    console.warn('[saveDialogPath] no folder for the save dialog:', err)
    return fileName
  }
}
