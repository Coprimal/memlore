import { afterEach, describe, expect, it } from 'vitest'
import { Editor } from '@tiptap/core'
import { buildSharedExtensions } from '../sharedExtensions'
import { UnfocusedEditGuard } from './UnfocusedEditGuard'

// WebKit: a click on a button outside, then Backspace on the empty line under some
// videos, and WebKit deleted all of them without ProseMirror seeing the key.
describe('UnfocusedEditGuard', () => {
  let editor: Editor
  afterEach(() => {
    editor.destroy()
    document.body.innerHTML = ''
  })

  // <p>Hello</p>(0-7) <video/>(7-8) <video/>(8-9) <p></p>(9-11) <p>World</p>(11-18)
  const EMPTY_LINE = 10
  const IN_WORD = 14
  it.each([
    { edit: 'deleteContentBackward', at: EMPTY_LINE, cancelled: true },
    { edit: 'deleteWordBackward', at: EMPTY_LINE, cancelled: true },
    { edit: 'deleteHardLineBackward', at: EMPTY_LINE, cancelled: true },
    { edit: 'deleteContentForward', at: EMPTY_LINE, cancelled: true },
    { edit: 'insertParagraph', at: IN_WORD, cancelled: true },
    // The browser does these as before: typing goes on after such a click.
    { edit: 'deleteContentBackward', at: IN_WORD, cancelled: false },
    { edit: 'insertText', at: EMPTY_LINE, cancelled: false },
    { edit: 'insertCompositionText', at: IN_WORD, cancelled: false },
    { edit: 'deleteCompositionText', at: IN_WORD, cancelled: false },
    { edit: 'insertFromComposition', at: IN_WORD, cancelled: false },
    // With the focus in the entry nothing changes.
    { edit: 'deleteContentBackward', at: EMPTY_LINE, focus: 'entry', cancelled: false },
    // A key for a control inside the entry never edits.
    { edit: 'insertText', at: IN_WORD, focus: 'control', cancelled: true },
    { edit: 'deleteContentBackward', at: EMPTY_LINE, focus: 'control', cancelled: true },
  ])('$edit at $at, focus on $focus: cancelled $cancelled', ({ edit, at, focus, cancelled }) => {
    editor = new Editor({
      element: document.body,
      extensions: [...buildSharedExtensions(), UnfocusedEditGuard],
      content: '<p>Hello</p><video src="x"></video><video src="x"></video><p></p><p>World</p>',
    })
    editor.commands.setTextSelection(at)
    const focused = { entry: editor.view.dom, control: editor.view.nodeDOM(7) as HTMLElement }
    if (focus) {
      const el = focused[focus as keyof typeof focused]
      el.tabIndex = 0 // jsdom focuses no contenteditable and no video
      el.focus()
    }
    const event = new InputEvent('beforeinput', {
      inputType: edit,
      bubbles: true,
      cancelable: true,
    })
    editor.view.dom.dispatchEvent(event)
    expect(event.defaultPrevented).toBe(cancelled)
    expect(editor.getHTML().match(/<video/g)).toHaveLength(2)
  })
})
