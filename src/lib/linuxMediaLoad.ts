/**
 * Loading `<video>` and `<audio>` in WebKitGTK.
 *
 * A blob that WebKitGTK loads with preload "auto" goes through a 2 MB ring
 * buffer (GStreamer's `queue2`) that overwrites bytes the demuxer still needs.
 * A larger file then now and then fails with "source not supported", stays
 * without metadata, or crashes the web process. With preload "metadata" there is
 * no such buffer. These switch an element to "auto" whatever its attribute says:
 * `autoplay`, `play()` before the metadata has loaded, and `load()` for every
 * source after it. So on Linux the app uses none of them on a blob.
 */

/** Without metadata after this long a blob is stuck; it normally takes well under a second. */
const STUCK_AFTER_MS = 2000
/** The same when giving up comes next: a slow load must not end as a failed one. */
const GIVE_UP_AFTER_MS = 15_000
/** WebKitGTK refuses a longer `data:` URL: 40 MB of video loaded, 60 MB did not. */
const MAX_DATA_URL_BYTES = 40_000_000

const hasMetadata = (media: HTMLMediaElement) => media.readyState >= HTMLMediaElement.HAVE_METADATA

/** Plays `media` once its metadata has loaded; rejects when the load fails or gets stuck. */
export async function playOnceLoaded(media: HTMLMediaElement): Promise<void> {
  if (!hasMetadata(media)) {
    await new Promise<void>((resolve, reject) => {
      const loaded = new AbortController()
      const settle = (done: () => void) => () => {
        clearTimeout(timer)
        loaded.abort()
        done()
      }
      const fail = settle(() => reject(media.error ?? new Error('media load is stuck')))
      const timer = setTimeout(fail, GIVE_UP_AFTER_MS)
      media.addEventListener('loadedmetadata', settle(resolve), { signal: loaded.signal })
      media.addEventListener('error', fail, { signal: loaded.signal })
    })
  }
  await media.play()
}

/**
 * Loads `src` in place of the current source. A new source pauses the element,
 * goes back to the start and drops the speed.
 */
export function reloadInPlace(media: HTMLMediaElement, src = media.src) {
  const { currentTime, playbackRate, paused } = media
  media.src = src
  media.playbackRate = playbackRate
  if (currentTime > 0) media.currentTime = currentTime
  if (!paused) void playOnceLoaded(media).catch(() => {})
}

function toDataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(reader.result as string)
    reader.onerror = () => reject(reader.error ?? new Error('unreadable blob'))
    reader.readAsDataURL(blob)
  })
}

/**
 * Watches a video that loads `blob` through its object URL. Without the ring
 * buffer WebKitGTK reads a file from start to end, and a video whose sound is
 * not stored close to its picture never gets its metadata that way. Such a video
 * loads as a `data:` URL, which costs more memory. `onGiveUp` runs when that does
 * not help either or the file is too large for it, and on an error after the
 * metadata had loaded. Returns the clean-up, which also frees the player of a
 * removed element.
 */
export function watchVideoLoad(
  video: HTMLVideoElement,
  blob: Blob | undefined,
  onGiveUp: () => void,
): () => void {
  const dataUrlSource = blob && blob.size <= MAX_DATA_URL_BYTES ? blob : undefined
  let stopped = false
  let timer: ReturnType<typeof setTimeout> | undefined

  const stop = () => {
    stopped = true
    clearTimeout(timer)
    video.removeEventListener('error', onFailure)
  }
  const giveUp = () => {
    if (stopped) return
    stop()
    onGiveUp()
  }
  const expectMetadata = (ms: number) => {
    clearTimeout(timer)
    timer = setTimeout(() => {
      if (!hasMetadata(video)) onFailure()
    }, ms)
  }
  let attempt: 'blob' | 'reading' | 'data' = 'blob'
  const onFailure = () => {
    if (attempt === 'reading') return
    if (hasMetadata(video) || attempt === 'data' || !dataUrlSource) return giveUp()
    attempt = 'reading'
    clearTimeout(timer)
    toDataUrl(dataUrlSource).then((url) => {
      if (stopped) return
      if (hasMetadata(video)) {
        // The blob came through in the meantime, and may have failed after that.
        attempt = 'blob'
        if (video.error) giveUp()
        return
      }
      attempt = 'data'
      reloadInPlace(video, url)
      expectMetadata(GIVE_UP_AFTER_MS)
    }, giveUp)
  }

  video.addEventListener('error', onFailure)
  expectMetadata(dataUrlSource ? STUCK_AFTER_MS : GIVE_UP_AFTER_MS)
  return () => {
    stop()
    freeOnceRemoved(video)
  }
}

/**
 * WebKitGTK keeps the player of a removed element, with its buffers and its open
 * sound stream, until the element is garbage collected. Dropping the source
 * frees them at once. Waits a tick: a clean-up can run before the removal, or
 * without one (a new source, React Strict Mode).
 */
export function freeOnceRemoved(media: HTMLMediaElement) {
  setTimeout(() => {
    if (media.isConnected) return
    media.removeAttribute('src')
    media.load()
  })
}
