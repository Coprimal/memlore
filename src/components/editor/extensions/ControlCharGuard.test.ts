import { afterEach, describe, expect, it } from 'vitest'
import { Editor } from '@tiptap/core'
import { buildSharedExtensions } from '../sharedExtensions'
import { ControlCharGuard } from './ControlCharGuard'

// WebKit sends a key press for Escape (U+001B): a selected video was replaced by it.
describe('ControlCharGuard', () => {
  let editor: Editor
  afterEach(() => {
    editor.destroy()
    document.body.innerHTML = ''
  })

  it.each([
    { key: 'Escape', charCode: 27, kept: true },
    { key: 'Shift+Tab on macOS', charCode: 25, kept: true },
    { key: 'Delete', charCode: 127, kept: true },
    { key: 'a letter', charCode: 97, kept: false },
  ])('$key over a selected video keeps it: $kept', ({ charCode, kept }) => {
    editor = new Editor({
      element: document.body,
      extensions: [...buildSharedExtensions(), ControlCharGuard],
      content: '<p>Hello</p><video src="x"></video><p></p>',
    })
    editor.commands.setNodeSelection(7)
    editor.view.dom.dispatchEvent(
      new KeyboardEvent('keypress', { charCode, bubbles: true, cancelable: true }),
    )
    expect(editor.getHTML().includes('<video')).toBe(kept)
    expect(editor.getText().includes(String.fromCharCode(charCode))).toBe(!kept)
  })
})
