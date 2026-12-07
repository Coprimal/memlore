import { useEffect, useState } from 'react'
import { isWeb } from '../lib/platform'
import { getVideoTranscodeAvailability, type VideoTranscodeAvailability } from '../lib/tauri'

export type VideoTranscodeState = VideoTranscodeAvailability | 'loading'

/**
 * Whether this computer can compress video: `'available'` on macOS,
 * `'needs_codec_download'` where a codec must be fetched first (the Linux
 * plan), `'unavailable'` otherwise. The web build never transcodes, so it
 * answers `'unavailable'` without calling the backend. A failed call also
 * resolves to `'unavailable'`: the settings row then keeps videos as they are.
 */
export function useVideoTranscodeAvailability(): VideoTranscodeState {
  const [state, setState] = useState<VideoTranscodeState>(isWeb ? 'unavailable' : 'loading')

  useEffect(() => {
    if (isWeb) return
    let cancelled = false
    getVideoTranscodeAvailability()
      .then((result) => {
        if (!cancelled) setState(result)
      })
      .catch(() => {
        if (!cancelled) setState('unavailable')
      })
    return () => {
      cancelled = true
    }
  }, [])

  return state
}
