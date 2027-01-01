import { isWindows } from './platform'
import { copyWithoutHistory } from './tauri'

/**
 * Copies a secret (the recovery words). Windows keeps a history of what a page
 * copies, so there the app does it, marked to stay out of that history. A failure
 * there is passed on: falling back to the page's copy would leave the secret in it.
 *
 * TODO(later): the same for macOS and Linux (docs/LATER.md, "Copied recovery words
 * on macOS and Linux").
 */
export async function copySecret(text: string): Promise<void> {
  if (isWindows()) await copyWithoutHistory(text)
  else await navigator.clipboard.writeText(text)
}
