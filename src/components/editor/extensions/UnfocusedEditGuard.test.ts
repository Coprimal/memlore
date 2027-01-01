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

// WebKit on macOS: click a photo, click the star, type. The keys went to the page, no
// `beforeinput` came, and the letters were lost.
describe('a letter with a photo, video or audio clip selected and the focus outside', () => {
  let editor: Editor
  afterEach(() => {
    editor.destroy()
    document.body.innerHTML = ''
  })

  interface Case {
    name: string
    clip?: string
    key?: KeyboardEventInit
    /** The HTML of the element that has the focus instead of the page. */
    focus?: string
    change?: (dom: HTMLElement) => void
    isTyped: boolean
  }
  it.each<Case>([
    { name: 'a photo', isTyped: true },
    { name: 'a video', clip: 'video', isTyped: true },
    { name: 'a voice memo', clip: 'audio', isTyped: true },
    { name: 'a capital letter', key: { key: 'Q', shiftKey: true }, isTyped: true },
    { name: 'a focused button', focus: '<button></button>', isTyped: true },
    // Not a letter for the entry.
    { name: 'Space', key: { key: ' ' }, isTyped: false },
    { name: 'Space on a button', focus: '<button></button>', key: { key: ' ' }, isTyped: false },
    { name: 'a named key', key: { key: 'ArrowDown' }, isTyped: false },
    { name: 'Cmd', key: { key: 'q', metaKey: true }, isTyped: false },
    { name: 'Ctrl', key: { key: 'q', ctrlKey: true }, isTyped: false },
    { name: 'Alt', key: { key: 'q', altKey: true }, isTyped: false },
    { name: 'a composition', key: { key: 'q', isComposing: true }, isTyped: false },
    { name: 'a key of an input method', key: { key: 'q', keyCode: 229 }, isTyped: false },
    // Something else has the focus.
    { name: 'an input', focus: '<input>', isTyped: false },
    { name: 'a textarea', focus: '<textarea></textarea>', isTyped: false },
    { name: 'a select', focus: '<select></select>', isTyped: false },
    { name: 'another editable', focus: '<p contenteditable tabindex="0"></p>', isTyped: false },
    { name: 'the controls of a video', focus: '<video tabindex="0"></video>', isTyped: false },
    // Not the entry that the user is at.
    { name: 'an open dialog', change: (dom) => dom.setAttribute('inert', ''), isTyped: false },
    {
      name: 'a hidden entry',
      change: (dom) => Object.assign(dom, { checkVisibility: () => false }),
      isTyped: false,
    },
    { name: 'a read-only entry', change: () => editor.setEditable(false), isTyped: false },
    {
      name: 'a page selection elsewhere',
      change: () => document.getSelection()!.collapse(document.body, 0),
      isTyped: false,
    },
    {
      name: 'a caret in the text',
      change: () => editor.commands.setTextSelection(3),
      isTyped: false,
    },
  ])('$name: typed $isTyped', ({ clip = 'img', key = { key: 'q' }, focus, change, isTyped }) => {
    editor = new Editor({
      element: document.body,
      extensions: [...buildSharedExtensions(), NodeSelectionClick, UnfocusedEditGuard],
      content: `<p>Hello</p><${clip} src="x"></${clip}><p>World</p>`,
      editorProps: { handleScrollToSelection: () => true }, // jsdom has no layout
    })
    const { dom } = editor.view
    dom.tabIndex = 0 // jsdom focuses no contenteditable
    editor.commands.setNodeSelection(7)
    document.getSelection()!.setBaseAndExtent(dom, 1, dom, 2)
    if (focus) {
      const outside = document.body.appendChild(document.createElement('div'))
      outside.innerHTML = focus
      ;(outside.firstElementChild as HTMLElement).focus()
      document.getSelection()!.setBaseAndExtent(dom, 1, dom, 2)
    }
    change?.(dom)

    const before = document.activeElement!
    const press = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...key })
    before.dispatchEvent(press)
    // Else the browser sends no keypress.
    expect(press.defaultPrevented).toBe(false)
    expect(document.activeElement).toBe(isTyped ? dom : before)
    const charCode = key.key!.charCodeAt(0)
    const init = { ...key, charCode, bubbles: true, cancelable: true }
    document.activeElement!.dispatchEvent(new KeyboardEvent('keypress', init))
    expect(editor.getHTML()).toContain(`<${clip}`)
    expect(editor.getText()).toContain(isTyped ? `${key.key}World` : 'World')
    if (!isTyped) expect(editor.getText()).not.toMatch(/q/i)
  })
})
