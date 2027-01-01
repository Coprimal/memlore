import { Extension } from '@tiptap/core'
import { NodeSelection, Plugin, TextSelection } from '@tiptap/pm/state'
import type { EditorView } from '@tiptap/pm/view'
import { focusInPlace } from '../../../lib/overlayFocus'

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

export const UnfocusedEditGuard = Extension.create({
  name: 'unfocusedEditGuard',

  addProseMirrorPlugins() {
    return [
      new Plugin({
        props: {
          handleDOMEvents: {
            beforeinput: guardUnfocusedEdit,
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
