import { afterEach, describe, expect, it } from 'vitest'
import { Editor } from '@tiptap/core'
import Collaboration from '@tiptap/extension-collaboration'
import * as Y from 'yjs'
import { buildSharedExtensions } from '../sharedExtensions'
import { NodeSelectionClick } from './NodeSelectionClick'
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
  const VIDEO = 7
  const EMPTY_LINE = 10
  const IN_WORD = 14
  const setUp = () => {
    editor = new Editor({
      element: document.body,
      extensions: [...buildSharedExtensions(), NodeSelectionClick, UnfocusedEditGuard],
      content: '<p>Hello</p><video src="x"></video><video src="x"></video><p></p><p>World</p>',
      editorProps: { handleScrollToSelection: () => true }, // jsdom has no layout
    })
    editor.view.dom.tabIndex = 0 // jsdom focuses no contenteditable and no video
    return (inputType: string) => {
      const event = new InputEvent('beforeinput', {
        inputType,
        data: inputType === 'insertText' ? 'q' : null,
        bubbles: true,
        cancelable: true,
      })
      editor.view.dom.dispatchEvent(event)
      return event
    }
  }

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
    // A selected video stays: the letter goes to the next text.
    { edit: 'insertText', at: VIDEO, cancelled: true },
    // With the focus in the entry nothing changes.
    { edit: 'deleteContentBackward', at: EMPTY_LINE, focus: 'entry', cancelled: false },
    // A key for the controls of a video never edits.
    { edit: 'insertText', at: IN_WORD, focus: 'video', cancelled: true },
    { edit: 'deleteContentBackward', at: EMPTY_LINE, focus: 'video', cancelled: true },
  ])('$edit at $at, focus on $focus: cancelled $cancelled', ({ edit, at, focus, cancelled }) => {
    const fire = setUp()
    if (at === VIDEO) editor.commands.setNodeSelection(at)
    else editor.commands.setTextSelection(at)
    const focused = { entry: editor.view.dom, video: editor.view.nodeDOM(VIDEO) as HTMLElement }
    if (focus) {
      const el = focused[focus as keyof typeof focused]
      el.tabIndex = 0
      el.focus()
    }
    expect(fire(edit).defaultPrevented).toBe(cancelled)
    expect(editor.getHTML().match(/<video/g)).toHaveLength(2)
    expect(document.activeElement === editor.view.dom).toBe(
      focus !== 'video' && !edit.includes('Composition'),
    )
  })

  // A synced edit in the caret's line had moved the page's caret to the start of the
  // line, where WebKit's Backspace deleted every video above.
  it.each([
    { edit: 'deleteContentBackward', text: 'World' },
    { edit: 'insertText', text: 'Woqrld' },
  ])('$edit with the caret of the page moved away: $text', ({ edit, text }) => {
    const fire = setUp()
    const { view } = editor
    editor.commands.setTextSelection(IN_WORD)
    const page = document.getSelection()!
    page.collapse(view.domAtPos(12).node, 0)
    expect(fire(edit).defaultPrevented).toBe(true)
    expect(editor.getText()).toContain(text)
    expect(view.posAtDOM(page.anchorNode!, page.anchorOffset)).toBe(view.state.selection.anchor)
  })

  // Ctrl+Z after it did nothing: without the focus ProseMirror never got the key.
  it('gives the entry the focus at a paste', () => {
    setUp()
    editor.commands.setTextSelection(IN_WORD)
    const clipboardData = { getData: (type: string) => (type === 'text/plain' ? 'xy' : '') }
    const paste = Object.assign(new Event('paste', { bubbles: true, cancelable: true }), {
      clipboardData,
    })
    editor.view.dom.dispatchEvent(paste)
    expect(editor.getText()).toContain('Woxyrld')
    expect(document.activeElement).toBe(editor.view.dom)
  })
})

// WebKit's own undo left a deleted video away and took the text typed before instead.
describe('undo with the focus outside the entry', () => {
  let editor: Editor
  afterEach(() => {
    editor.destroy()
    document.body.innerHTML = ''
  })

  /** <p>Hello</p>, then a video inserted and the focus taken away. */
  const setUp = () => {
    editor = new Editor({
      element: document.body,
      extensions: [
        ...buildSharedExtensions(),
        Collaboration.configure({ document: new Y.Doc() }),
        UnfocusedEditGuard,
      ],
      editorProps: { handleScrollToSelection: () => true }, // jsdom has no layout
    })
    const { dom } = editor.view
    dom.tabIndex = 0 // jsdom focuses no contenteditable
    editor.commands.insertContent('<video src="x"></video>')
    document.getSelection()!.collapse(dom, 0)
    return dom
  }
  const hasVideo = () => editor.getHTML().includes('<video')
  const menu = (inputType: string) =>
    new InputEvent('beforeinput', { inputType, bubbles: true, cancelable: true })
  const key = (init: KeyboardEventInit) =>
    new KeyboardEvent('keydown', { ctrlKey: true, bubbles: true, cancelable: true, ...init })

  it.each([
    { by: 'the page', at: 'entry', undo: menu('historyUndo'), redo: menu('historyRedo') },
    {
      by: 'the keys',
      at: 'page',
      undo: key({ key: 'z' }),
      redo: key({ key: 'Z', keyCode: 90, shiftKey: true }),
    },
  ])('runs the undo of the entry for $by', ({ at, undo, redo }) => {
    const dom = setUp()
    const target = at === 'entry' ? dom : document.body
    target.dispatchEvent(undo)
    expect(undo.defaultPrevented).toBe(true)
    expect(hasVideo()).toBe(false)
    expect(document.activeElement).toBe(dom)
    ;(at === 'entry' ? dom : document.activeElement!).dispatchEvent(redo)
    expect(redo.defaultPrevented).toBe(true)
    expect(hasVideo()).toBe(true)
  })

  // WebKit goes on from the text of the title to that of the entry.
  it('leaves the entry and the focus alone for the undo of a field', () => {
    const dom = setUp()
    const title = document.body.appendChild(document.createElement('input'))
    title.focus()
    document.getSelection()!.collapse(dom, 0) // a focused field can leave the caret there
    const inTitle = key({ key: 'z' })
    title.dispatchEvent(inTitle)
    expect(inTitle.defaultPrevented).toBe(false)
    const inEntry = menu('historyUndo')
    dom.dispatchEvent(inEntry)
    expect(inEntry.defaultPrevented).toBe(true)
    expect(hasVideo()).toBe(true)
    expect(document.activeElement).toBe(title)
  })
})
