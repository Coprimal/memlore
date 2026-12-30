import { useCallback, useEffect, useState } from 'react'
import {
  getHevcDecodeAvailability,
  openMediaExternally,
  type VideoTranscodeAvailability,
} from '../lib/tauri'

export { openHevcExtensionPage } from '../lib/tauri'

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

/** Whether this computer can decode HEVC video, `null` until it is known. Only
 * mount it on Windows: every other OS answers `'available'`. */
export function useHevcDecodeAvailability(): VideoTranscodeAvailability | null {
  const [availability, setAvailability] = useState<VideoTranscodeAvailability | null>(null)

  useEffect(() => {
    let cancelled = false
    getHevcDecodeAvailability()
      .then((result) => {
        if (!cancelled) setAvailability(result)
      })
      .catch((err) => {
        console.warn('[useHevcDecodeAvailability] no answer about HEVC:', err)
      })
    return () => {
      cancelled = true
    }
  }, [])

  return availability
}
