import { Extension } from '@tiptap/core'
import { Plugin } from '@tiptap/pm/state'
import type { EditorView } from '@tiptap/pm/view'
import { focusInPlace } from '../../../lib/overlayFocus'

/** The key that ProseMirror binds for an edit, or nothing for text, pastes and input methods. */
function keyOf(inputType: string): string | null {
  if (/^delete\w*Backward$/.test(inputType)) return 'Backspace'
  if (/^delete\w*Forward$/.test(inputType)) return 'Delete'
  return inputType === 'insertParagraph' ? 'Enter' : null
}

/**
 * WebKit edits at the page's caret, also when the entry does not have the focus: a
 * click on any button outside takes it away. ProseMirror then never sees the key, and
 * WebKit's own Backspace on an empty line deleted every photo and video above it at once.
 *
 * So ProseMirror gets the key here. What it leaves to the browser, such as a letter or
 * a Backspace inside a word, goes on as before: typing after such a click must work.
 * Only a key meant for a control inside the entry, such as a video, never edits.
 */
export function guardUnfocusedEdit(view: EditorView, event: InputEvent): boolean {
  if (view.hasFocus() || event.target !== view.dom) return false
  if (event.isComposing || view.composing || event.inputType.includes('Composition')) return false
  if (!view.dom.contains(document.activeElement)) {
    const key = keyOf(event.inputType)
    const press = key && new KeyboardEvent('keydown', { key, cancelable: true })
    if (!press || !view.someProp('handleKeyDown', (handle) => handle(view, press))) return false
    focusInPlace(view)
  }
  event.preventDefault()
  return true
}

export const UnfocusedEditGuard = Extension.create({
  name: 'unfocusedEditGuard',

  addProseMirrorPlugins() {
    return [new Plugin({ props: { handleDOMEvents: { beforeinput: guardUnfocusedEdit } } })]
  },
})
