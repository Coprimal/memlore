import { useCallback, useState } from 'react'
import { openMediaExternally } from '../lib/tauri'

/** Opens a HEIC photo that the webview cannot show in the system's image viewer. */
export function useOpenMediaExternally(mediaId: string) {
  const [opening, setOpening] = useState(false)
  const [failed, setFailed] = useState(false)

  const open = useCallback(async () => {
    setOpening(true)
    setFailed(false)
    try {
      await openMediaExternally(mediaId)
    } catch (err) {
      console.warn('[useOpenMediaExternally] could not open the photo:', err)
      setFailed(true)
    } finally {
      setOpening(false)
    }
  }, [mediaId])

  return { open, opening, failed }
}
