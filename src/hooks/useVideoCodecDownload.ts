import { listen } from '@tauri-apps/api/event'
import { useCallback, useEffect, useState } from 'react'
import {
  downloadOpenh264,
  getOpenh264Status,
  getVideoTranscodeAvailability,
  removeOpenh264,
  type Openh264Status,
  type VideoTranscodeAvailability,
} from '../lib/tauri'

/** `commands/compression.rs` → `OPENH264_PROGRESS_EVENT`, a whole percent. */
const PROGRESS_EVENT = 'openh264:download-progress'
const POLL_MS = 1000

/**
 * The optional download of Cisco's OpenH264 library. Mount it on Linux only:
 * the web build and the demo do not have these commands.
 *
 * `onAvailability` gets the new answer of `get_video_transcode_availability`
 * once a download or removal is over; pass a stable function.
 */
export function useVideoCodecDownload(
  onAvailability: (availability: VideoTranscodeAvailability) => void,
) {
  /** `null` while loading, and where there is no build for this computer. */
  const [status, setStatus] = useState<Openh264Status | null>(null)
  const [percent, setPercent] = useState(0)
  const [removing, setRemoving] = useState(false)
  const [removeFailed, setRemoveFailed] = useState(false)
  const downloading = status?.state === 'downloading'

  const refresh = useCallback(async () => {
    const next = await getOpenh264Status()
    if (next?.state !== 'downloading') onAvailability(await getVideoTranscodeAvailability())
    setStatus(next)
  }, [onAvailability])

  useEffect(() => {
    let cancelled = false
    getOpenh264Status()
      .then((next) => {
        if (!cancelled) setStatus(next)
      })
      .catch(() => {})
    return () => {
      cancelled = true
    }
  }, [])

  // Polled, because the download may have been started before Settings was
  // closed and opened again: nobody here waits for its end then.
  useEffect(() => {
    if (!downloading) return
    const unlisten = listen<number>(PROGRESS_EVENT, (event) => setPercent(event.payload))
    const timer = setInterval(() => void refresh().catch(() => {}), POLL_MS)
    return () => {
      clearInterval(timer)
      void unlisten.then((stop) => stop()).catch(() => {})
    }
  }, [downloading, refresh])

  /** Only ever call this from a click: it is the user's consent. */
  async function download() {
    setPercent(0)
    setRemoveFailed(false)
    setStatus((prev) => prev && { ...prev, state: 'downloading' })
    // A failure is part of the status that is read next.
    await downloadOpenh264().catch(() => {})
    await refresh().catch(() => {})
  }

  async function remove() {
    setRemoving(true)
    setRemoveFailed(false)
    try {
      await removeOpenh264()
    } catch {
      setRemoveFailed(true)
    }
    await refresh().catch(() => {})
    setRemoving(false)
  }

  return { status, percent, removing, removeFailed, download, remove }
}
