import type { TiptapEditorHTMLElement } from '@tiptap/core'

/** WebKitGTK names Shift+Tab "Unidentified": GTK sends it as another key symbol. */
export function isTabKey(e: Pick<KeyboardEvent, 'key' | 'code' | 'keyCode'>): boolean {
  return e.key === 'Tab' || (e.key === 'Unidentified' && (e.code === 'Tab' || e.keyCode === 9))
}

const EDITOR = '[contenteditable="true"]'

/** How many open dialogs hold an editor. */
const holds = new WeakMap<Element, number>()

const hasCaret = (editor: Element) => editor.contains(document.getSelection()?.anchorNode ?? null)

/**
 * Makes every editor outside `dialog` inert. WebKit types at the page's selection,
 * not at the focused element: with a button of the dialog focused, letters,
 * Backspace and input methods still went into the entry behind it.
 *
 * Returns the release, which also gives the focus back to `focusBack`.
 */
export function holdEditorsBehind(dialog: Element): (focusBack: HTMLElement | null) => void {
  const held = Array.from(document.querySelectorAll<TiptapEditorHTMLElement>(EDITOR)).filter(
    (el) => !dialog.contains(el) && !el.parentElement?.closest(EDITOR),
  )
  const withCaret = held.find(hasCaret)
  for (const el of held) {
    holds.set(el, (holds.get(el) ?? 0) + 1)
    el.setAttribute('inert', '')
  }
  return (focusBack) => {
    for (const el of held) {
      const left = (holds.get(el) ?? 1) - 1
      holds.set(el, left)
      if (left === 0) el.removeAttribute('inert')
    }
    focusBack?.focus({ preventScroll: true })
    // WebKit drops the caret of an inert editor when the focus moves within the dialog.
    if (
      withCaret?.isConnected &&
      !withCaret.hasAttribute('inert') &&
      !hasCaret(withCaret) &&
      document.activeElement === document.body
    ) {
      withCaret.editor?.view.focus()
    }
  }
}
