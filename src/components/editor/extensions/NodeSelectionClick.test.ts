import { afterEach, describe, expect, it, vi } from 'vitest'
import { Editor } from '@tiptap/core'
import Collaboration from '@tiptap/extension-collaboration'
import { yUndoPluginKey } from '@tiptap/y-tiptap'
import * as Y from 'yjs'
import { insertMediaNodes } from '../../../lib/insertMediaNodes'
import { leaveSelectedMedia } from '../../../lib/selectedMedia'
import { buildSharedExtensions } from '../sharedExtensions'
import { dropNodeSelectionOnClick, NodeSelectionClick } from './NodeSelectionClick'
import { UnfocusedEditGuard } from './UnfocusedEditGuard'

// WebKit: Play on a video, a click on the empty line after it, a letter: the
// video was replaced, because the click did not take the selection off it.
describe('dropNodeSelectionOnClick', () => {
  let editor: Editor
  afterEach(() => {
    editor.destroy()
    document.body.innerHTML = ''
  })

  // <p>Hello</p>(0-7) <video/>(7-8) <p></p>(8-10)
  it.each([
    { on: 'the empty line', at: 8, dropped: true },
    { on: 'the clip itself', at: 7, dropped: false },
    { on: 'the empty line, with Shift', at: 8, shiftKey: true, dropped: false },
    { on: 'the empty line, right button', at: 8, button: 2, dropped: false },
    { on: 'the empty line, with the caret in text', at: 8, caret: true, dropped: false },
  ])('$on: $dropped', ({ at, button = 0, shiftKey = false, caret, dropped }) => {
    editor = new Editor({
      element: document.body,
      extensions: buildSharedExtensions(),
      content: '<p>Hello</p><video src="x"></video><p></p>',
    })
    if (caret) editor.commands.setTextSelection(3)
    else editor.commands.setNodeSelection(7)
    const { view } = editor
    const selection = document.getSelection()!
    selection.setBaseAndExtent(view.dom, 1, view.dom, 2)
    dropNodeSelectionOnClick(view, { target: view.nodeDOM(at), button, shiftKey } as never)
    expect(selection.rangeCount).toBe(dropped ? 0 : 1)
  })
})

describe('a press on a video', () => {
  let editor: Editor
  afterEach(() => {
    editor.destroy()
    document.body.innerHTML = ''
  })

  // <p>Hello</p>(0-7) <video/>(7-8) <img/>(8-9) <p>World</p>(9-16)
  const setUp = () => {
    editor = new Editor({
      element: document.body,
      extensions: [...buildSharedExtensions(), NodeSelectionClick],
      content: '<p>Hello</p><video src="x"></video><img src="x"><p>World</p>',
    })
    // jsdom has no layout.
    vi.spyOn(editor.view, 'posAtCoords').mockReturnValue({ pos: 7, inside: 7 })
    const video = editor.view.nodeDOM(7) as HTMLVideoElement
    video.className = 'media-node' // from the node view, which needs React
    return (type: string, clientX = 0, clientY = 0) => {
      const event = new MouseEvent(type, { bubbles: true, cancelable: true, clientX, clientY })
      video.dispatchEvent(event)
      return event
    }
  }

  // WebKit: a cancelled `mouseup` leaves the slider of the native controls held, so it
  // follows the mouse and takes every later click.
  it('selects the clicked video and leaves the whole click to its controls', () => {
    const fire = setUp()
    for (const type of ['mousedown', 'mouseup', 'click', 'mousedown', 'mouseup', 'click']) {
      expect(fire(type, 4, 4).defaultPrevented).toBe(false)
    }
    expect(editor.state.selection.toJSON()).toEqual({ type: 'node', anchor: 7 })
  })

  // Backspace after moving the slider deleted the video.
  it.each([
    { x: 4, y: 4, selected: true },
    { x: 5, y: 0, selected: false },
    { x: 0, y: -5, selected: false },
  ])('released $x, $y px away: selected $selected', ({ x, y, selected }) => {
    const fire = setUp()
    editor.commands.setTextSelection(3)
    fire('mousedown')
    fire('mouseup', x, y)
    fire('click', x, y)
    expect(editor.state.selection.toJSON()).toEqual(
      selected ? { type: 'node', anchor: 7 } : { type: 'text', anchor: 3, head: 3 },
    )
  })

  // The slider released elsewhere: the photo looked unselected, and the next insert
  // replaced it. At the start of the text after it, Backspace deleted it.
  it('takes the selection off another photo or video, which Backspace then keeps', () => {
    const fire = setUp()
    editor.commands.setNodeSelection(8)
    fire('mousedown')
    expect(editor.state.selection.toJSON()).toEqual({ type: 'text', anchor: 15, head: 15 })
    editor.commands.keyboardShortcut('Backspace')
    expect(editor.getHTML()).toContain('<img')
  })

  // Backspace went to WebKit instead, which deleted every photo and video above the caret.
  it('gives the entry the focus back when a slider is released elsewhere', () => {
    const fire = setUp()
    const { dom } = editor.view
    dom.tabIndex = 0 // jsdom focuses no contenteditable
    fire('mousedown')
    const video = editor.view.nodeDOM(7) as HTMLVideoElement
    video.tabIndex = 0
    video.focus()
    document.body.dispatchEvent(new MouseEvent('mouseup', { bubbles: true }))
    expect(document.activeElement).toBe(dom)
  })

  // A native menu takes the release: the click on the title field then lost the focus.
  it('leaves the focus alone at the release of a later click', () => {
    const fire = setUp()
    const { dom } = editor.view
    dom.tabIndex = 0
    fire('mousedown')
    document.body.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }))
    document.body.dispatchEvent(new MouseEvent('mouseup', { bubbles: true }))
    expect(document.activeElement).not.toBe(dom)
  })
})

// WebKitGTK: Play on a voice memo, then a letter, and the letter replaced the memo.
describe('a photo, video or audio clip and typed text', () => {
  let editor: Editor
  afterEach(() => {
    editor.destroy()
    document.body.innerHTML = ''
  })

  // <p>Hello</p>(0-7) <clip/>(7-8) <p>World</p>(8-15)
  const setUp = (clip: string) => {
    editor = new Editor({
      element: document.body,
      extensions: [...buildSharedExtensions(), NodeSelectionClick],
      content: `<p>Hello</p><${clip} src="x"></${clip}><p>World</p>`,
      editorProps: { handleScrollToSelection: () => true }, // jsdom has no layout
    })
    editor.view.dom.tabIndex = 0 // jsdom focuses no contenteditable
  }

  it.each(['icon', 'button', 'slider'])('keeps the caret at a press on the %s', (part) => {
    setUp('audio')
    const { view } = editor
    vi.spyOn(view, 'posAtCoords').mockReturnValue({ pos: 7, inside: 7 })
    editor.commands.setTextSelection(3)
    const memo = view.nodeDOM(7) as HTMLElement
    memo.className = 'media-node'
    memo.innerHTML = '<button><svg></svg></button><input type="range">'
    const target = memo.querySelector({ icon: 'svg', button: 'button', slider: 'input' }[part]!)!
    for (const type of ['mousedown', 'mouseup', 'click']) {
      target.dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true }))
    }
    expect(editor.state.selection.toJSON()).toEqual({ type: 'text', anchor: 3, head: 3 })
    expect(document.activeElement).toBe(view.dom)
  })

  it.each([
    { clip: 'img', key: 'q', text: 'qWorld' },
    { clip: 'video', key: 'q', text: 'qWorld' },
    { clip: 'audio', key: 'q', text: 'qWorld' },
    { clip: 'video', key: ' ', text: 'World' },
  ])('$key does not replace a selected $clip', ({ clip, key, text }) => {
    setUp(clip)
    editor.commands.setNodeSelection(7)
    const charCode = key.charCodeAt(0)
    const press = new KeyboardEvent('keypress', { key, charCode, bubbles: true, cancelable: true })
    editor.view.dom.dispatchEvent(press)
    expect(press.defaultPrevented).toBe(true)
    expect(editor.getHTML()).toContain(`<${clip}`)
    expect(editor.state.doc.lastChild!.textContent).toBe(text)
  })
})

// Click a photo, click the star, paste: the pasted text took the place of the photo.
// So did a picture, table or template from the toolbar, and the photo was then deleted.
describe('a paste or an insert with a photo, video or audio clip selected', () => {
  let editor: Editor
  afterEach(() => {
    editor.destroy()
    document.body.innerHTML = ''
  })

  interface Case {
    what: string
    data?: Record<string, string>
    /** An insert instead of a paste. */
    insert?: (editor: Editor) => void
    after: string | RegExp
  }
  const ways: Case[] = [
    { what: 'text', data: { 'text/plain': 'new ' }, after: '<p>new World</p>' },
    {
      what: 'an address',
      data: { 'text/plain': 'https://a.example' },
      after: 'https://a.example</a>World</p>',
    },
    {
      what: 'paragraphs',
      data: { 'text/html': '<p>one</p><p>two</p>' },
      after: '<p>one</p><p>twoWorld</p>',
    },
    // Copied in the entry, or from a page.
    {
      what: 'a picture',
      data: { 'text/html': '<img src="new">' },
      after: /^<img[^>]*"new"[^>]*><p>W/,
    },
    // The entry saves the bytes first, then puts the picture where the caret was.
    { what: 'picture bytes', after: /^<img[^>]*"new"[^>]*><p>W/ },
    {
      what: 'an inserted picture and video',
      insert: (e) =>
        insertMediaNodes(e, [
          { type: 'image', src: 'new', mediaId: 'm1' },
          { type: 'video', src: 'new', mediaId: 'm2' },
        ]),
      after: /^<img[^>]*"m1"[^>]*><video[^>]*"m2"[^>]*><\/video><p>W/,
    },
    {
      what: 'a template',
      insert: (e) => {
        leaveSelectedMedia(e.view)
        e.chain().focus().insertContent('<h2>Day</h2><p>Good</p>').run()
      },
      after: '<h2>Day</h2><p>Good</p><p>World</p>',
    },
    {
      what: 'a table',
      insert: (e) => {
        leaveSelectedMedia(e.view)
        e.chain().focus().insertTable({ rows: 1, cols: 1 }).run()
      },
      after: /^<table.*<\/table><p>World/,
    },
  ]
  const cases = ['img', 'video', 'audio'].flatMap((clip) =>
    ['entry', 'page'].flatMap((focus) => ways.map((way) => ({ clip, focus, ...way }))),
  )

  it.each(cases)(
    '$what keeps the $clip, focus on the $focus',
    ({ clip, focus, what, data, insert, after }) => {
      editor = new Editor({
        element: document.body,
        extensions: [
          ...buildSharedExtensions(),
          NodeSelectionClick,
          UnfocusedEditGuard,
          Collaboration.configure({ document: new Y.Doc() }),
        ],
        editorProps: {
          handleScrollToSelection: () => true, // jsdom has no layout
          handlePaste: (view) => {
            if (what !== 'picture bytes') return false
            editor.commands.setTextSelection(view.state.selection.anchor)
            insertMediaNodes(editor, [{ type: 'image', src: 'new', mediaId: 'm' }])
            return true
          },
        },
      })
      const { dom } = editor.view
      dom.tabIndex = 0 // jsdom focuses no contenteditable
      editor.commands.setContent(`<p>Hello</p><${clip} src="x"></${clip}><p>World</p>`)
      yUndoPluginKey.getState(editor.state)!.undoManager.clear()
      editor.commands.setNodeSelection(7)
      if (focus === 'entry') dom.focus()
      const html = editor.getHTML()
      const kept = html.slice(0, html.indexOf('<p>World'))

      const clipboardData = { getData: (type: string) => data?.[type] ?? '' }
      const paste = new Event('paste', { bubbles: true, cancelable: true })
      if (insert) insert(editor)
      else dom.dispatchEvent(Object.assign(paste, { clipboardData }))

      expect(editor.getHTML().startsWith(kept)).toBe(true)
      expect(editor.getHTML().slice(kept.length)).toMatch(after)
      editor.commands.undo()
      expect(editor.getHTML()).toBe(html)
    },
  )
})
