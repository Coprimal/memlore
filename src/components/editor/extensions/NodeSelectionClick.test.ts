import { afterEach, describe, expect, it, vi } from 'vitest'
import { Editor } from '@tiptap/core'
import Collaboration from '@tiptap/extension-collaboration'
import { yUndoPluginKey } from '@tiptap/y-tiptap'
import * as Y from 'yjs'
import { insertMediaNodes } from '../../../lib/insertMediaNodes'
import { insertTable, insertTemplate } from '../../../lib/selectedMedia'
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
// So did a picture, table or template from the toolbar. Nobody asked for that.
describe('a paste or an insert with a photo, video or audio clip selected', () => {
  let editor: Editor
  afterEach(() => {
    editor.destroy()
    document.body.innerHTML = ''
  })

  interface Way {
    what: string
    data?: Record<string, string>
    /** An insert instead of a paste. */
    insert?: (editor: Editor) => void
  }
  const text: Way = { what: 'text', data: { 'text/plain': 'new ' } }
  const lines: Way = { what: 'paragraphs', data: { 'text/html': '<p>one</p><p>two</p>' } }
  const rich: Way = { what: 'rich text', data: { 'text/html': '<p><strong>new</strong></p>' } }
  const cells: Way = {
    what: 'cells',
    data: { 'text/html': '<table><tr><td>A</td><td>B</td></tr></table>' },
  }
  // The entry saves the bytes first, then puts the picture where the caret was.
  const bytes: Way = { what: 'picture bytes', data: { Files: '' } }
  const pictures: Way = {
    what: 'an inserted picture and video',
    insert: (e) =>
      insertMediaNodes(e, [
        { type: 'image', src: 'new', mediaId: 'm1' },
        { type: 'video', src: 'new', mediaId: 'm2' },
      ]),
  }
  const template: Way = {
    what: 'a template',
    insert: (e) => insertTemplate(e, '<h2>Day</h2><p>Good</p>'),
  }
  const table: Way = { what: 'a table', insert: insertTable }

  /** The tags and the text only. */
  const plain = (html: string) =>
    html.replace(/<colgroup>.*?<\/colgroup>/g, '').replace(/<(\w+)[^>]*>/g, '<$1>')
  const row = (cell: string, ...texts: string[]) =>
    `<tr>${texts.map((t) => `<${cell}><p>${t}</p></${cell}>`).join('')}</tr>`
  const empty = row('td', '', '', '')
  const TABLE = `<table><tbody>${row('th', '', '', '')}${empty}${empty}</tbody></table>`
  const PASTED = `<table><tbody>${row('td', 'A', 'B')}</tbody></table>`

  /** Dispatches it in the entry `content`, whose picture or clip with the src `x` is selected. */
  const act = (content: string, { what, data, insert }: Way, focus = 'entry') => {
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
          if (what !== bytes.what) return false
          editor.commands.setTextSelection(view.state.selection.anchor)
          insertMediaNodes(editor, [{ type: 'image', src: 'new', mediaId: 'm' }])
          return true
        },
      },
    })
    const { dom } = editor.view
    dom.tabIndex = 0 // jsdom focuses no contenteditable
    editor.commands.setContent(content)
    yUndoPluginKey.getState(editor.state)!.undoManager.clear()
    editor.state.doc.descendants((node, pos) => {
      if (node.attrs.src === 'x') editor.commands.setNodeSelection(pos)
    })
    if (focus === 'entry') dom.focus()

    const clipboardData = {
      types: Object.keys(data ?? {}),
      items: [],
      getData: (type: string) => data?.[type] ?? '',
    }
    const paste = new Event('paste', { bubbles: true, cancelable: true })
    if (insert) insert(editor)
    else dom.dispatchEvent(Object.assign(paste, { clipboardData }))
  }

  const cases = ['img', 'video', 'audio'].flatMap((clip) =>
    ['entry', 'page'].flatMap((focus) =>
      [
        { way: text, after: '<p>new World</p>' },
        {
          way: { what: 'an address', data: { 'text/plain': 'https://a.example' } },
          after: '<p><a>https://a.example</a>World</p>',
        },
        {
          way: lines,
          after: '<p>one</p><p>twoWorld</p>',
        },
        // Copied in the entry, or from a page.
        {
          way: { what: 'a picture', data: { 'text/html': '<img src="new">' } },
          after: '<img><p>World</p>',
        },
        { way: bytes, after: '<img><p>World</p>' },
        { way: pictures, after: '<img><video></video><p>World</p>' },
        { way: template, after: '<h2>Day</h2><p>Good</p><p>World</p>' },
        { way: table, after: `${TABLE}<p>World</p>` },
      ].map((c) => ({ clip, focus, what: c.way.what, ...c })),
    ),
  )
  it.each(cases)('$what keeps the $clip, focus on the $focus', ({ clip, focus, way, after }) => {
    const end = clip === 'img' ? '' : `</${clip}>`
    act(`<p>Hello</p><${clip} src="x">${end}<p>World</p>`, way, focus)
    expect(plain(editor.getHTML())).toBe(`<p>Hello</p><${clip}>${end}${after}`)
    editor.commands.undo()
    expect(plain(editor.getHTML())).toBe(`<p>Hello</p><${clip}>${end}<p>World</p>`)
  })

  // The next text can belong to something else: cells pasted over a photo before a table
  // overwrote the first cells of the table.
  const grid = `<table><tbody>${row('td', 'c1', 'c2')}${row('td', 'c3', 'c4')}</tbody></table>`
  const beforeTable = (added: string) => `<img>${added}${grid}<p></p>`
  const inItem = (added: string) =>
    `<ul><li><p>a</p><img>${added}</li><li><p>b</p></li></ul><p></p>`
  const inCell = (added: string) =>
    `<table><tbody><tr><td><img>${added}</td><td><p>c2</p></td></tr></tbody></table><p></p>`
  const beforeHeading = (added: string) => `<img>${added}<h2>T</h2><p></p>`
  const beforeDivider = (added: string) => `<img>${added}<hr><p>b</p>`
  const beforeVideo = (added: string) => `<img>${added}<video></video><p>b</p>`
  const beforeCode = (added: string) => `<img>${added}<pre><code>x</code></pre><p></p>`
  const places = [
    { where: 'before a table', at: beforeTable, way: text, added: '<p>new </p>' },
    { where: 'before a table', at: beforeTable, way: cells, added: PASTED },
    { where: 'before a table', at: beforeTable, way: bytes, added: '<img>' },
    { where: 'before a table', at: beforeTable, way: table, added: TABLE },
    { where: 'before a table', at: beforeTable, way: { what: 'nothing', data: {} }, added: '' },
    { where: 'before a heading', at: beforeHeading, way: text, added: '<p>new </p>' },
    { where: 'before a heading', at: beforeHeading, way: lines, added: '<p>one</p><p>two</p>' },
    { where: 'before a divider', at: beforeDivider, way: text, added: '<p>new </p>' },
    { where: 'before a video', at: beforeVideo, way: text, added: '<p>new </p>' },
    { where: 'before a video', at: beforeVideo, way: bytes, added: '<img>' },
    { where: 'at the end of a list item', at: inItem, way: text, added: '<p>new </p>' },
    {
      where: 'at the end of a list item',
      at: inItem,
      way: pictures,
      added: '<img><video></video>',
    },
    {
      where: 'at the end of a list item',
      at: inItem,
      way: template,
      added: '<h2>Day</h2><p>Good</p>',
    },
    { where: 'alone in a cell', at: inCell, way: text, added: '<p>new </p>' },
    {
      where: 'before code',
      at: beforeCode,
      way: rich,
      added: '<p><strong>new</strong></p>',
    },
  ].map((c) => ({ what: c.way.what, ...c }))
  it.each(places)('$what goes right after a photo $where', async ({ at, way, added }) => {
    act(at('').replace('<img>', '<img src="x">').replace('<video>', '<video src="v">'), way)
    // Without data ProseMirror waits for what the browser itself pastes.
    if (!added) await new Promise((resolve) => setTimeout(resolve, 60))
    expect(plain(editor.getHTML())).toBe(at(added))
    if (added) editor.commands.undo()
    expect(plain(editor.getHTML())).toBe(at(''))
  })
})
