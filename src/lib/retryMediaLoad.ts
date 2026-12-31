const MAX_RELOADS = 3
/** Without metadata after this long the load is stuck; each retry waits longer. */
const STUCK_AFTER_MS = 2000

/**
 * Loads the source of `media` again. `load()` alone pauses it, goes back to the
 * start and drops the speed.
 */
export function reloadInPlace(media: HTMLMediaElement) {
  const { currentTime, playbackRate, paused } = media
  media.load()
  media.playbackRate = playbackRate
  if (currentTime > 0) media.currentTime = currentTime
  if (!paused) void media.play().catch(() => {})
}

/**
 * Loads the source of a media element again when it fails or gets stuck.
 *
 * WebKitGTK now and then cannot load a blob that is fine (about one MP4 of 5 MB
 * in seven): the element reports "source not supported", or stays without
 * metadata for good. Loading again helps. `onGiveUp` runs when the last retry
 * fails or gets stuck too, and on an error after the metadata had loaded.
 * Returns the clean-up.
 */
export function retryMediaLoad(media: HTMLMediaElement, onGiveUp?: () => void): () => void {
  let reloads = 0
  let timer: ReturnType<typeof setTimeout> | undefined
  const hasMetadata = () => media.readyState >= HTMLMediaElement.HAVE_METADATA

  const reload = () => {
    reloads += 1
    reloadInPlace(media)
  }
  // Runs at every start of a load, also one that the owner of the element asked for.
  const watch = () => {
    clearTimeout(timer)
    timer = setTimeout(
      () => {
        if (hasMetadata()) return
        if (reloads < MAX_RELOADS) reload()
        else onGiveUp?.()
      },
      STUCK_AFTER_MS * (reloads + 1),
    )
  }
  const onError = () => {
    if (!hasMetadata() && reloads < MAX_RELOADS) {
      reload()
      return
    }
    clearTimeout(timer)
    onGiveUp?.()
  }

  media.addEventListener('loadstart', watch)
  media.addEventListener('error', onError)
  watch()
  return () => {
    clearTimeout(timer)
    media.removeEventListener('loadstart', watch)
    media.removeEventListener('error', onError)
  }
}
