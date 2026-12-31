import type { TiptapEditorHTMLElement } from '@tiptap/core'
import type { EditorView } from '@tiptap/pm/view'

/**
 * The focus contract of every overlay (dialog, slide-over, search, palette,
 * enlarged media), used through `useOverlayFocus`: remember where the user was,
 * keep keys out of the entry behind, keep Tab inside, and on close give back the
 * focus and the caret.
 */

const EDITOR = '[contenteditable="true"]'

const FOCUSABLE = [
  'a[href]',
  'button:not([disabled])',
  'input:not([disabled])',
  'select:not([disabled])',
  'textarea:not([disabled])',
  'audio[controls]',
  'video[controls]',
  '[tabindex]:not([tabindex="-1"])',
].join(', ')

/** Every focusable element of an overlay, without hidden ones. */
export function focusableIn(overlay: Element): HTMLElement[] {
  return Array.from(overlay.querySelectorAll<HTMLElement>(FOCUSABLE)).filter((el) => {
    const { display, visibility } = getComputedStyle(el)
    return (
      !el.closest('[aria-hidden="true"]') &&
      display !== 'none' &&
      visibility !== 'hidden' &&
      // Hidden by an ancestor. Not in jsdom.
      el.checkVisibility?.() !== false
    )
  })
}

/** WebKitGTK names Shift+Tab "Unidentified": GTK sends it as another key symbol. */
export function isTabKey(e: Pick<KeyboardEvent, 'key' | 'code' | 'keyCode'>): boolean {
  return e.key === 'Tab' || (e.key === 'Unidentified' && (e.code === 'Tab' || e.keyCode === 9))
}

const isPage = (el: Element | null) => !el || el === document.body

/** Only a click focused it: WebKitGTK and Chromium do that, WebKit on macOS focuses nothing. */
const isClickedButton = (el: Element | null) =>
  el?.tagName === 'BUTTON' && !el.matches(':focus-visible')

/**
 * The text field that had the focus at the last mouse press, until the next key.
 * That press takes the focus away before the clicked button opens an overlay, and the
 * page's caret does not tell: it is not in the entry then.
 */
let fieldBeforePress: HTMLElement | null = null
/** From a keydown until the keypress that WebKit sends in the same task is over. */
let isKeyRunning = false
if (typeof document !== 'undefined') {
  const track = (e: Event) => {
    const active = document.activeElement
    const isField = e.type === 'mousedown' && active?.matches('input, textarea')
    fieldBeforePress = isField ? (active as HTMLElement) : null
    if (e.type !== 'keydown') return
    isKeyRunning = true
    setTimeout(() => (isKeyRunning = false))
  }
  document.addEventListener('mousedown', track, true)
  document.addEventListener('keydown', track, true)
  // Enter on a button clicks it from the keypress, which is then over.
  document.addEventListener('click', () => (isKeyRunning = false), true)
}

/**
 * Focuses the entry where it is scrolled to. With a photo, video or audio clip
 * selected, WebKit scrolls to where the caret was, even with `preventScroll`: a long
 * entry jumped to its end after a press on the controls of a video, and the selected
 * video was out of sight after its enlarged view closed.
 */
export function focusInPlace(view: EditorView): void {
  if (!view.editable || view.hasFocus()) return
  const scroller = view.dom.closest('[data-editor-scroll-container]')
  const top = scroller?.scrollTop ?? 0
  view.focus()
  if (scroller) scroller.scrollTop = top
}

/** The open overlays with the places their focus goes back to, the topmost one last. */
const open: { overlay: Element; places: HTMLElement[] }[] = []
/** How many open overlays hold an editor. */
const holds = new WeakMap<Element, number>()

/**
 * Where the user is, as the places to give the focus back to, best first. Call it
 * while rendering the overlay: `autoFocus` moves the focus before any effect runs.
 *
 * The text field or the editor the user came from goes before a clicked button.
 */
export function rememberPlaces(): HTMLElement[] {
  const focused = document.activeElement as HTMLElement | null
  const anchor = document.getSelection()?.anchorNode
  let caret = anchor instanceof Element ? anchor : anchor?.parentElement
  caret = caret?.closest(EDITOR)
  // The entry, not an editable part of one of its blocks.
  for (let el = caret; el; el = el.parentElement?.closest(EDITOR)) caret = el
  const isPressed = isPage(focused) || isClickedButton(focused)
  const button = isPage(focused) ? null : focused
  const places = isPressed ? [fieldBeforePress, caret, button] : [focused, caret]
  // An overlay opened from another one, which may be gone when this one closes.
  return [...places, ...(open.at(-1)?.places ?? [])].filter((el) => !!el) as HTMLElement[]
}

/**
 * Runs `close` on Escape and consumes the key. Unconsumed, WebKit goes on from the
 * keydown to a keypress on whatever has the focus by then, and the entry typed the
 * Escape character over a selected photo or video.
 */
export function closeOnEscape(e: KeyboardEvent, close: () => void): void {
  if (e.key !== 'Escape') return
  e.preventDefault()
  close()
}

/**
 * Makes every editor outside `overlay` inert. WebKit types at the page's selection,
 * not at the focused element: with a button of the overlay focused, letters,
 * Backspace and input methods still went into the entry behind it. Call it after
 * the focus moved into the overlay.
 *
 * Returns the release, which gives the focus and the caret back to the first of
 * `places` that can take it, or else to the overlay underneath. When a key closed the
 * overlay it waits until that key is over: its keypress (see `closeOnEscape`) must not
 * reach the page behind. Otherwise at once: a dialog that inserts something focuses the
 * entry in the next frame, which an inert entry would refuse.
 */
export function holdPageBehind(overlay: Element, places: HTMLElement[]): () => void {
  const entry = { overlay, places }
  open.push(entry)
  const held = Array.from(document.querySelectorAll(EDITOR)).filter(
    (el) => !overlay.contains(el) && !el.parentElement?.closest(EDITOR),
  )
  for (const el of held) {
    holds.set(el, (holds.get(el) ?? 0) + 1)
    el.setAttribute('inert', '')
  }
  const release = () => {
    open.splice(open.indexOf(entry), 1)
    for (const el of held) {
      const left = (holds.get(el) ?? 1) - 1
      holds.set(el, left)
      if (left === 0) el.removeAttribute('inert')
    }
    // Under a dialog still open, only that dialog can take it, not the page behind.
    const top = open.at(-1)?.overlay
    const back =
      places.find((el) => el.isConnected && !el.closest('[inert]') && (!top || top.contains(el))) ??
      (top && focusableIn(top)[0])
    const active = document.activeElement
    // Never take the focus from something else that got it meanwhile, but do take it
    // from a button behind that closed the overlay.
    const isFree = isPage(active) || overlay.contains(active) || isClickedButton(active)
    if (!back || !isFree) return
    // The editor's own focus also puts its caret back. A real focus, not only a
    // caret: without one WebKitGTK does not start the input method for the next key.
    const { editor } = back as TiptapEditorHTMLElement
    if (editor) focusInPlace(editor.view)
    else back.focus({ preventScroll: true })
  }
  return () => {
    if (isKeyRunning) setTimeout(release)
    else release()
  }
}

/**
 * Keeps Tab inside `overlay`. `pressed` is the element of the last mouse press in it:
 * after a click WebKit often has nothing focused, also when the clicked button is
 * gone, and Tab would go on from there to the page behind.
 */
export function trapTab(overlay: Element, e: KeyboardEvent, pressed: Element | null): void {
  if (!isTabKey(e) || e.defaultPrevented) return
  const focusable = focusableIn(overlay)
  if (e.shiftKey) focusable.reverse()
  if (focusable.length === 0) return
  const isTopmost = () => open.at(-1)?.overlay === overlay
  const active = document.activeElement
  let from: Element | null = null
  if (isPage(active)) {
    if (!isTopmost()) return
    if (pressed?.isConnected) from = pressed
  } else if (active === overlay) {
    if (!e.shiftKey) from = overlay
  } else if (active !== focusable.at(-1)) {
    // The browser moves it. WebKit on macOS can skip the buttons, and so the end.
    setTimeout(() => {
      const now = document.activeElement
      const isBehind = isPage(now) || document.getElementById('root')?.contains(now)
      if (isBehind && !overlay.contains(now) && isTopmost()) {
        focusable[0].focus({ preventScroll: true })
      }
    })
    return
  }
  const side = e.shiftKey ? Node.DOCUMENT_POSITION_PRECEDING : Node.DOCUMENT_POSITION_FOLLOWING
  const next = from && focusable.find((el) => from.compareDocumentPosition(el) & side)
  e.preventDefault()
  ;(next ?? focusable[0]).focus({ preventScroll: true })
}
