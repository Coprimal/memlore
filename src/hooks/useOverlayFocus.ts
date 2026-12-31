import { useEffect, useRef, type RefObject } from 'react'
import { holdPageBehind, rememberPlaces, trapTab } from '../lib/overlayFocus'

interface Options {
  /** For an overlay that stays mounted while closed. Default true. */
  open?: boolean
  /** What gets the focus on open; nothing moves when it returns nothing. */
  initialFocus: (overlay: HTMLElement) => HTMLElement | null | undefined
  /** Gets the focus back on close, instead of what had it on open. */
  returnTo?: RefObject<HTMLElement | null>
}

/** The focus contract of every overlay: see `lib/overlayFocus.ts`. */
export function useOverlayFocus(
  ref: RefObject<HTMLElement | null>,
  { open = true, initialFocus, returnTo }: Options,
): void {
  const placesRef = useRef<HTMLElement[] | null>(null)
  if (!open) placesRef.current = null
  else placesRef.current ??= rememberPlaces()
  const initialFocusRef = useRef(initialFocus)
  initialFocusRef.current = initialFocus

  useEffect(() => {
    const overlay = ref.current
    const places = placesRef.current
    if (!open || !overlay || !places) return
    const trigger = returnTo?.current

    // `preventScroll`: WKWebView's focus algorithm walks the ancestor scroll
    // chain even into a portaled fixed dialog, which can shift <html>'s
    // scrollTop and clip the TitleBar. See globals.css.
    initialFocusRef.current(overlay)?.focus({ preventScroll: true })
    const release = holdPageBehind(overlay, trigger ? [trigger, ...places] : places)

    let pressed: Element | null = null
    const onMouseDown = (e: MouseEvent) => {
      pressed = e.target as Element
    }
    const onKeyDown = (e: KeyboardEvent) => trapTab(overlay, e, pressed)
    overlay.addEventListener('mousedown', onMouseDown, true)
    document.addEventListener('keydown', onKeyDown)
    return () => {
      overlay.removeEventListener('mousedown', onMouseDown, true)
      document.removeEventListener('keydown', onKeyDown)
      release()
    }
  }, [open, ref, returnTo])
}
