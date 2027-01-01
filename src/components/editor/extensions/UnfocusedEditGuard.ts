import { Extension, type Editor } from '@tiptap/core'
import { NodeSelection, Plugin, TextSelection } from '@tiptap/pm/state'
import type { EditorView } from '@tiptap/pm/view'
import { focusInPlace } from '../../../lib/overlayFocus'
import { isMediaSelected } from '../../../lib/selectedMedia'

/** The key that ProseMirror binds for an edit, or nothing for text, pastes and input methods. */
function keyOf(inputType: string): string | null {
  if (/^delete\w*Backward$/.test(inputType)) return 'Backspace'
  if (/^delete\w*Forward$/.test(inputType)) return 'Delete'
  return inputType === 'insertParagraph' ? 'Enter' : null
}

/**
 * Whether the page's caret is not the entry's. A synced edit in the caret's own line
 * moves the page's caret to the start of that line, and ProseMirror repairs that only
 * with the focus. The entry's caret is the right one: when a key or a click moves the
 * page's, WebKit focuses the entry as well.
 */
function isPageCaretStale(view: EditorView): boolean {
  const { selection } = view.state
  const page = view.dom.ownerDocument.getSelection()
  if (!(selection instanceof TextSelection) || !page?.anchorNode || !page.focusNode) return false
  if (!view.dom.contains(page.anchorNode) || !view.dom.contains(page.focusNode)) return false
  return (
    view.posAtDOM(page.anchorNode, page.anchorOffset) !== selection.anchor ||
    view.posAtDOM(page.focusNode, page.focusOffset) !== selection.head
  )
}

/**
 * WebKit edits at the page's caret, also when the entry does not have the focus: a
 * click on any button outside takes it away. ProseMirror then never sees the key, and
 * WebKit's own Backspace on an empty line deleted every photo and video above it at once.
 *
 * So the entry gets the focus back and ProseMirror the key. What it leaves to the
 * browser, such as a letter or a Backspace inside a word, goes on as before: typing
 * after such a click must work. Only not at a stale caret, which WebKit would still
 * use: a letter goes in at the right one, and a Backspace has to be pressed again.
 * A key meant for the controls of a video never edits.
 */
export function guardUnfocusedEdit(view: EditorView, event: InputEvent): boolean {
  if (view.hasFocus() || event.target !== view.dom) return false
  if (event.isComposing || view.composing || event.inputType.includes('Composition')) return false
  if (!(document.activeElement instanceof HTMLVideoElement)) {
    const key = keyOf(event.inputType)
    const text = event.inputType === 'insertText' && event.data
    if (!key && !text) return false
    const isStale = isPageCaretStale(view)
    focusInPlace(view)
    const { selection } = view.state
    const { from, to } = selection
    const insert = () => view.state.tr.insertText(text || '')
    let isHandled = false
    if (key) {
      const press = new KeyboardEvent('keydown', { key, cancelable: true })
      isHandled = !!view.someProp('handleKeyDown', (handle) => handle(view, press))
    } else if (text && (isStale || selection instanceof NodeSelection)) {
      isHandled = !!view.someProp('handleTextInput', (h) => h(view, from, to, text, insert))
    }
    if (!isHandled && !isStale) return false
    if (!isHandled && text) view.dispatch(insert())
  }
  event.preventDefault()
  return true
}

/** Whether the user is at the entry, only without the focus: not in a field, nor at a video. */
function isAtEntry(view: EditorView): boolean {
  if (document.activeElement?.matches('input, textarea, video')) return false
  return view.dom.contains(view.dom.ownerDocument.getSelection()?.anchorNode ?? null)
}

/**
 * WebKit's own undo knows only what WebKit typed: after a click outside it left a paste
 * or a deleted video as it was and took pieces out of older text. The entry's undo runs
 * instead, also with the focus, where only the Edit menu comes here. From the title field
 * WebKit's undo goes on into the entry: that only stops.
 */
function undoInEntry({ view, commands }: Editor, event: InputEvent): boolean {
  const isUndo = event.inputType === 'historyUndo'
  if (!isUndo && event.inputType !== 'historyRedo') return false
  if (event.target !== view.dom) return false
  event.preventDefault()
  if (!isAtEntry(view)) return true
  focusInPlace(view)
  // Behind a dialog the entry takes no focus.
  if (view.hasFocus()) (isUndo ? commands.undo : commands.redo)()
  return true
}

/** With nothing that WebKit could undo there is only the key, on the page or a button. */
function undoKeyOutside(view: EditorView, event: KeyboardEvent): void {
  if (event.defaultPrevented || view.hasFocus() || !isAtEntry(view)) return
  if (!(event.metaKey || event.ctrlKey) || !/^[yz]$/i.test(event.key)) return
  focusInPlace(view)
  if (!view.hasFocus()) return
  view.someProp('handleKeyDown', (handle) => handle(view, event))
  event.preventDefault() // also with nothing left to undo, as ProseMirror does
}

/**
 * One character of text, also from Option or AltGr (Windows sends that as Ctrl+Alt). Not
 * Space, which a focused button needs.
 */
function isLetterKey(event: KeyboardEvent): boolean {
  const { key, code, keyCode } = event
  const isAltGraph = event.altKey && event.getModifierState('AltGraph')
  if (event.metaKey || (event.ctrlKey && !isAltGraph) || event.isComposing) return false
  // 229: an input method has the key, as Telex has every letter, and may hide its name.
  // Arrows, Enter and the like keep theirs, or show in the code.
  if (keyCode === 229 && /^(Process|Unidentified)$/.test(key)) return /^(Key|Digit)/.test(code)
  return key.length === 1 && key.trim() !== ''
}

/**
 * With a photo selected and the focus outside, WebKit on macOS sends a letter nowhere:
 * the page gets the key, and no `beforeinput` follows. The keypress goes to what has the
 * focus after the keydown, so the entry takes the focus and ProseMirror then gets the
 * letter (see `NodeSelectionClick`). An input method writes its text there as well.
 * The page has one selection, so at most one entry acts.
 */
function letterKeyOutside(view: EditorView, event: KeyboardEvent): void {
  if (event.defaultPrevented || view.hasFocus() || !isAtEntry(view)) return
  if (!isLetterKey(event) || view.composing || !isMediaSelected(view.state)) return
  if (document.activeElement?.matches('select, [contenteditable]:not([contenteditable=false])')) {
    return
  }
  // Behind a dialog, or not on the screen.
  if (view.dom.closest('[inert]') || view.dom.checkVisibility?.() === false) return
  focusInPlace(view)
}

export const UnfocusedEditGuard = Extension.create({
  name: 'unfocusedEditGuard',

  addProseMirrorPlugins() {
    const { editor } = this
    return [
      new Plugin({
        view: (view) => {
          const { ownerDocument } = view.dom
          const onKey = (event: KeyboardEvent) => {
            undoKeyOutside(view, event)
            letterKeyOutside(view, event)
          }
          ownerDocument.addEventListener('keydown', onKey)
          return { destroy: () => ownerDocument.removeEventListener('keydown', onKey) }
        },
        props: {
          handleDOMEvents: {
            beforeinput: (view, event) =>
              undoInEntry(editor, event) || guardUnfocusedEdit(view, event),
            // ProseMirror pastes without the focus, but then never got the key for undo.
            paste: (view) => {
              focusInPlace(view)
              return false
            },
          },
        },
      }),
    ]
  },
})
