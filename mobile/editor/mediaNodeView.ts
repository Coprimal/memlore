import type { NodeViewRenderer } from '@tiptap/core'

import type { MediaPreview } from '../modules/memlore-core'
import { mediaRatio, ratioOf } from './mediaShape'

/**
 * How the mobile editor draws `image`, `video` and `audio` nodes: plain DOM,
 * no schema. The document holds only `data-media-id`; the picture comes from
 * native as a data URL and lives in this DOM alone. It must never reach the
 * Yjs document (no transaction, no `updateAttributes`), which would sync it to
 * every device.
 */

/** Translated by native; English when absent. */
export interface MediaLabels {
  /** On an image with no picture yet: a tap fetches it. */
  tapToLoad?: string
  /** On an image or video whose load failed: a tap retries. */
  error?: string
  /** On a node whose media is gone. */
  missing?: string
  /** The audio pill, and the spoken names of a photo and a video. */
  audio?: string
  photo?: string
  video?: string
}

const DEFAULT_LABELS: Required<MediaLabels> = {
  tapToLoad: 'Tap to load',
  error: 'Could not load. Tap to try again.',
  missing: 'Media not found',
  audio: 'Audio',
  photo: 'Photo',
  video: 'Video',
}

/** What native does for a media node; without `loadMedia` it stays a placeholder. */
export interface MediaHost {
  loadMedia?: (mediaId: string) => Promise<MediaPreview>
  openMedia?: (mediaId: string) => Promise<void>
  labels?: MediaLabels
  /** The stored size of a media item, before its picture is there. */
  sizeOf?: (mediaId: string) => MediaSize | undefined
}

/** Pixels; null when not known. */
export interface MediaSize {
  width: number | null
  height: number | null
}

/** `opening` is not here: it can overlap any of these (see `open`). */
type State = 'idle' | 'loading' | 'picture' | 'none' | 'error' | 'missing'

/** A picture this close to the shape already reserved for it does not change it. */
const SAME_SHAPE = 0.01
/** A click this soon after a handled tap is that tap's synthetic click. */
const TAP_CLICK_DEDUPE_MS = 1000

/**
 * Colours and radius are the `--media-*` variables `EntryEditorDom` sets from the theme. A label is
 * 15 px beside the body's 17 and grows with it; over a picture's box, which keeps its shape, only to
 * 1.6 times that (`CONTROL_TEXT_CAP`), or a long one would be cut.
 */
export const MEDIA_CSS = `
.memlore-media {
  display: block; position: relative; box-sizing: border-box; overflow: hidden;
  width: 100%; margin: 12px auto; aspect-ratio: 4 / 3;
  border-radius: var(--media-radius);
  background: var(--media-surface, color-mix(in srgb, currentColor 8%, transparent));
}
.memlore-media[data-type='video'] { aspect-ratio: 16 / 9 }
.memlore-media[data-type='audio'] { aspect-ratio: auto; width: fit-content; margin: 12px 0 }
.memlore-media[data-opening] { opacity: 0.6 }
.memlore-media img { position: absolute; inset: 0; width: 100%; height: 100%; object-fit: contain }
.memlore-media-label {
  position: absolute; inset: 0; display: flex; align-items: center; justify-content: center;
  padding: 12px; font-size: min(var(--editor-font-size) * 15 / 17, 24px);
  text-align: center; color: var(--media-text, inherit);
}
.memlore-media[data-type='video'] .memlore-media-label { align-items: flex-end }
.memlore-media[data-type='audio'] .memlore-media-label {
  position: static; padding: 8px 16px; font-size: calc(var(--editor-font-size) * 15 / 17);
}
.memlore-media-badge {
  position: absolute; top: 50%; left: 50%; width: 48px; height: 48px;
  transform: translate(-50%, -50%); border-radius: 50%;
  background: var(--media-badge, Canvas); color: var(--media-badge-icon, CanvasText);
}
.memlore-media-badge::before {
  content: ''; position: absolute; inset: 15px 13px 15px 17px;
  background: currentColor; clip-path: polygon(0 0, 100% 50%, 0 100%);
}
`

/** What a tap does, by node view element (see `installMediaTaps`). */
const taps = new WeakMap<Element, () => void>()

/** Drops the picture of each live node view and asks again (see `resetMedia`). */
const resets = new Set<() => void>()

/**
 * The lock view changed (a reveal or a re-lock): what a node may show has too.
 * Every picture goes at once and native is asked again, which refuses hidden
 * media. The document is not touched.
 */
export function resetMedia(): void {
  for (const reset of [...resets]) reset()
}

export function mediaNodeView(host: MediaHost): NodeViewRenderer {
  return ({ node }) => {
    const type = node.type.name
    const labels = { ...DEFAULT_LABELS, ...host.labels }
    const rawId: unknown = node.attrs['data-media-id']
    const mediaId =
      typeof rawId === 'string' && rawId !== '' && !node.attrs['data-media-missing'] ? rawId : null

    // An `<a>` with no `href`: contentPolicy.ts then tells a tap from a scroll
    // here as it does for links, and keeps the caret and the keyboard down.
    const dom = document.createElement(mediaId ? 'a' : 'div')
    dom.className = 'memlore-media'
    dom.dataset.type = type
    const label = document.createElement('span')
    label.className = 'memlore-media-label'
    dom.append(label)
    if (type === 'video') {
      const badge = document.createElement('span')
      badge.className = 'memlore-media-badge'
      dom.append(badge)
    }

    const typeName =
      type === 'audio' ? labels.audio : type === 'video' ? labels.video : labels.photo
    const alt: unknown = node.attrs.alt
    const name = typeof alt === 'string' && alt !== '' ? alt : typeName

    let state: State = 'idle'
    const show = (next: State) => {
      state = next
      dom.dataset.state = next
      let text = ''
      if (next === 'missing') text = labels.missing
      // An audio node never has a picture: its pill is complete as it is.
      else if (type === 'audio') text = name
      else if (next === 'error') text = labels.error
      // A video with no poster still plays: only its badge shows.
      else if (next === 'none' && type === 'image') text = labels.tapToLoad
      label.textContent = text
      dom.setAttribute('aria-label', text === '' || text === name ? name : `${name}, ${text}`)
    }

    let sized = false
    let ratio = mediaRatio(type, null, null)
    const setRatio = (next: number) => {
      if (Math.abs(next / ratio - 1) < SAME_SHAPE) return
      ratio = next
      dom.style.aspectRatio = String(next)
    }
    /** Reserves the media's shape, once. Not its width: a thumbnail reports its own, smaller one. */
    const reserve = (width: unknown, height: unknown) => {
      const next = ratioOf(width, height)
      if (sized || type === 'audio' || next === null) return
      sized = true
      setRatio(next)
    }
    // The stored size is only a first guess: a photo's can be its size before
    // its rotation, and the picture then corrects it.
    const stored = mediaId && type !== 'audio' ? host.sizeOf?.(mediaId) : undefined
    const guess = stored && ratioOf(stored.width, stored.height)
    if (guess) setRatio(guess)
    reserve(node.attrs.width, node.attrs.height)

    const showPicture = (url: string) => {
      const img = document.createElement('img')
      img.alt = ''
      img.draggable = false
      img.onload = () => reserve(img.naturalWidth, img.naturalHeight)
      img.onerror = () => {
        // Already dropped or replaced: the state is not this picture's.
        if (img.parentNode !== dom) return
        img.remove()
        show('error')
      }
      img.src = url
      dom.querySelector('img')?.remove()
      dom.prepend(img)
      show('picture')
    }

    if (!mediaId) {
      // No media row behind it. An embedded picture still shows, as the plain
      // `<img>` did; any other `src` is blocked by the content policy.
      const src: unknown = node.attrs.src
      if (type === 'image' && isPicture(src)) showPicture(src)
      else show('missing')
      return { dom }
    }

    let destroyed = false
    let near = false
    /** The app went to the background during a load, which native then aborts. */
    let interrupted = false
    /** Bumped by each load and reset: an older answer is dropped. */
    let latest = 0
    /** Resolves true when its answer was used. */
    const load = async (): Promise<boolean> => {
      if (!host.loadMedia) return false
      const seq = ++latest
      show('loading')
      try {
        const preview = await host.loadMedia(mediaId)
        if (destroyed || seq !== latest) return false
        reserve(preview.width, preview.height)
        const url = preview.dataUrl
        if ((preview.kind === 'image' || preview.kind === 'video') && isPicture(url)) {
          showPicture(url)
        } else {
          show('none')
          if (type !== 'audio') retryInterrupted()
        }
      } catch {
        if (destroyed || seq !== latest) return false
        show('error')
        retryInterrupted()
      }
      return true
    }
    /** The abort can arrive after the return to the foreground, as no picture or as an error. */
    const retryInterrupted = () => {
      if (!interrupted || document.visibilityState !== 'visible') return
      interrupted = false
      void load()
    }

    const open = async () => {
      if (!host.openMedia) return
      dom.dataset.opening = ''
      try {
        await host.openMedia(mediaId)
        // The full file is on the device now: an image can show itself.
        if (!destroyed && type === 'image' && state === 'none') void load()
      } catch {
        // Native shows why.
      } finally {
        delete dom.dataset.opening
      }
    }

    const tap = async () => {
      // A load only ever fetches the thumbnail. An image without one (HEIC
      // from a Mac) has no other way to load than to open the full file.
      const noPicture = state === 'none'
      if (type === 'image' && (noPicture || state === 'error')) {
        if ((await load()) && noPicture && state === 'none') void open()
        return
      }
      if (state === 'error') void load()
      void open()
    }

    const onVisibility = () => {
      if (document.visibilityState === 'hidden') interrupted = state === 'loading'
      else if (near && (state === 'error' || (state === 'none' && type !== 'audio'))) {
        interrupted = false
        void load()
      }
    }
    const onNear = (isNear: boolean) => {
      near = isNear
      if (near && state === 'idle') void load()
    }
    const reset = () => {
      latest += 1
      interrupted = document.visibilityState === 'hidden'
      dom.querySelector('img')?.remove()
      show('idle')
      onNear(near)
    }

    show('idle')
    dom.setAttribute('role', 'button')
    taps.set(dom, () => void tap())
    resets.add(reset)
    document.addEventListener('visibilitychange', onVisibility)
    // One screen above and below the visible one.
    const observer =
      typeof IntersectionObserver === 'function'
        ? new IntersectionObserver((entries) => onNear(entries.at(-1)?.isIntersecting ?? false), {
            rootMargin: '100% 0px',
          })
        : null
    if (observer) observer.observe(dom)
    // Not at once: TipTap builds the first view twice and destroys one copy.
    else queueMicrotask(() => !destroyed && onNear(true))

    // ProseMirror's defaults fit a node view with no content: it ignores DOM
    // changes in here, and redraws the node only when an attribute changes.
    return {
      dom,
      destroy: () => {
        destroyed = true
        resets.delete(reset)
        observer?.disconnect()
        document.removeEventListener('visibilitychange', onVisibility)
      },
    }
  }
}

/**
 * Runs a tapped media node's action. contentPolicy.ts has already seen the
 * event (capture phase) and called `preventDefault` when it is a tap or a
 * click on an `<a>`; a scroll or a long press is left alone. A click with no
 * touch before it is VoiceOver's or a pointer's.
 */
export function installMediaTaps(): () => void {
  let lastTapAt = -Infinity
  const onTap = (event: TouchEvent | MouseEvent) => {
    if (!event.defaultPrevented) return
    const point = 'changedTouches' in event ? event.changedTouches[0] : event
    // WebKit may target the editing host instead of the node under the finger.
    const media =
      mediaAt(event.target) ?? mediaAt(document.elementFromPoint(point.clientX, point.clientY))
    const tap = media && taps.get(media)
    if (!tap) return
    const now = Date.now()
    if (event.type === 'click' && now - lastTapAt <= TAP_CLICK_DEDUPE_MS) return
    lastTapAt = now
    tap()
  }
  document.addEventListener('touchend', onTap)
  document.addEventListener('click', onTap)
  return () => {
    document.removeEventListener('touchend', onTap)
    document.removeEventListener('click', onTap)
  }
}

function mediaAt(target: EventTarget | null): Element | null {
  return target instanceof Element ? target.closest('.memlore-media') : null
}

function isPicture(url: unknown): url is string {
  return typeof url === 'string' && url.startsWith('data:image/')
}
