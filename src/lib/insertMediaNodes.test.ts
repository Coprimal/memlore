import { afterEach, describe, expect, it, vi } from 'vitest'
import { Editor, type JSONContent } from '@tiptap/core'
import Collaboration from '@tiptap/extension-collaboration'
import { NodeSelection } from '@tiptap/pm/state'
import { yUndoPluginKey } from '@tiptap/y-tiptap'
import * as Y from 'yjs'
import { buildSharedExtensions } from '../components/editor/sharedExtensions'
import {
  createInlineMediaDeletionTracker,
  emitEntryDocDetached,
} from './inlineMediaDeletionTracker'
import { inlineMediaNodeType, insertMediaNodes, type InlineMediaItem } from './insertMediaNodes'
import { extractMediaIdsFromYDoc } from './yjs'

const ITEMS: InlineMediaItem[] = [
  { type: 'image', src: 'asset://1', mediaId: 'm1' },
  { type: 'video', src: 'asset://2', mediaId: 'm2' },
  { type: 'audio', src: 'asset://3', mediaId: 'm3' },
]

const p = (text?: string): JSONContent => ({
  type: 'paragraph',
  ...(text ? { content: [{ type: 'text', text }] } : {}),
})
const oldImage: JSONContent = {
  type: 'image',
  attrs: { src: 'asset://old', 'data-media-id': 'old' },
}
const list: JSONContent = {
  type: 'bulletList',
  content: [{ type: 'listItem', content: [p('x')] }],
}

const editors: Editor[] = []

function mount(content: JSONContent[]) {
  const doc = new Y.Doc()
  const editor = new Editor({
    extensions: [
      ...buildSharedExtensions(),
      Collaboration.configure({ document: doc, field: 'default' }),
    ],
  })
  editors.push(editor)
  editor.commands.setContent({ type: 'doc', content })
  return { editor, doc }
}

/** Every media node (by id) and textblock (by text), in document order. */
function blocks(editor: Editor) {
  const out: string[] = []
  editor.state.doc.descendants((n) => {
    const id: unknown = n.attrs['data-media-id']
    if (typeof id === 'string') out.push(`#${id}`)
    else if (n.isTextblock) out.push(n.textContent)
  })
  return out
}

/** What a key press does to the selection (ProseMirror's keypress handler). */
const type = (editor: Editor, text: string) =>
  editor.view.dispatch(editor.state.tr.insertText(text))

afterEach(() => {
  for (const e of editors.splice(0)) e.destroy()
})

describe('insertMediaNodes', () => {
  const caret = (from: number, to?: number) => (e: Editor) =>
    e.commands.setTextSelection(to === undefined ? from : { from, to })
  const node = (pos: number) => (e: Editor) => e.commands.setNodeSelection(pos)

  // Regression: one insert per item left the item before it node-selected, so
  // the next insert replaced it and only the last item stayed in the entry.
  it.each([
    ['an empty paragraph', [p()], caret(1), undefined, ['#m1', '#m2', '#m3', '']],
    ['the end of a text', [p('hello')], caret(6), undefined, ['hello', '#m1', '#m2', '#m3', '']],
    ['the middle of a text', [p('hello')], caret(3), undefined, ['he', '#m1', '#m2', '#m3', 'llo']],
    ['the start of a text', [p('hello')], caret(1), undefined, ['#m1', '#m2', '#m3', 'hello']],
    ['a text range', [p('hello')], caret(2, 4), undefined, ['h', '#m1', '#m2', '#m3', 'lo']],
    ['a list item', [list], caret(4), undefined, ['x', '#m1', '#m2', '#m3', '']],
    // A deliberate replace: only the selected `old` may go.
    [
      'a selected image',
      [p('a'), oldImage, p('b')],
      node(3),
      undefined,
      ['a', '#m1', '#m2', '#m3', 'b'],
    ],
    [
      'the end of the entry (Recover)',
      [p('a'), oldImage],
      node(3),
      'end' as const,
      ['a', '#old', '#m1', '#m2', '#m3', ''],
    ],
  ])('keeps every item, in order, at %s', (_where, content, place, position, expected) => {
    const { editor, doc } = mount(content)
    place(editor)
    let yjsUpdates = 0
    doc.on('update', () => yjsUpdates++)
    insertMediaNodes(editor, ITEMS, position)
    expect(blocks(editor)).toEqual(expected)
    expect(editor.state.selection).not.toBeInstanceOf(NodeSelection)

    // Moving the caret behind the media changes the selection only.
    const plain = mount(content)
    place(plain.editor)
    let plainUpdates = 0
    plain.doc.on('update', () => plainUpdates++)
    plain.editor
      .chain()
      .focus(position)
      .insertContent(
        ITEMS.map((i) => ({ type: i.type, attrs: { src: i.src, 'data-media-id': i.mediaId } })),
      )
      .run()
    expect(JSON.stringify(editor.getJSON())).toBe(JSON.stringify(plain.editor.getJSON()))
    expect(yjsUpdates).toBe(plainUpdates)
  })

  // Regression: the inserted node stayed selected, so the next action replaced
  // it and the tracker deleted its row and file when the entry was left.
  it.each<[string, (e: Editor) => void, string[]]>([
    [
      'a second insert',
      (e) => {
        insertMediaNodes(e, [ITEMS[0]])
        insertMediaNodes(e, [ITEMS[1]])
      },
      ['a', '#m1', '#m2', ''],
    ],
    [
      'typing',
      (e) => {
        insertMediaNodes(e, [ITEMS[0]])
        type(e, 'x')
      },
      ['a', '#m1', 'x'],
    ],
    [
      'typing after Recover',
      (e) => {
        insertMediaNodes(e, ITEMS, 'end')
        type(e, 'x')
      },
      ['a', '#m1', '#m2', '#m3', 'x'],
    ],
  ])('%s keeps the media inserted before it', (_what, act, expected) => {
    const { editor, doc } = mount([p('a')])
    editor.commands.setTextSelection(2)
    const deleteMedia = vi.fn(() => Promise.resolve())
    const tracker = createInlineMediaDeletionTracker({ deleteMedia })
    editor.on('update', () => tracker.observe('e1', extractMediaIdsFromYDoc(doc)))

    act(editor)
    emitEntryDocDetached('e1', extractMediaIdsFromYDoc(doc), false)
    tracker.dispose()

    expect(blocks(editor)).toEqual(expected)
    expect(deleteMedia.mock.calls).toEqual([])
  })

  it('undoes and redoes the insert as one step', () => {
    const { editor, doc } = mount([p('a')])
    // The undo manager merges edits made within 500 ms; start a new step.
    yUndoPluginKey.getState(editor.state)?.undoManager.stopCapturing()
    editor.commands.setTextSelection(2)
    insertMediaNodes(editor, ITEMS)

    editor.commands.undo()
    expect(extractMediaIdsFromYDoc(doc).size).toBe(0)
    expect(blocks(editor)[0]).toBe('a')
    editor.commands.redo()
    expect(blocks(editor)).toEqual(['a', '#m1', '#m2', '#m3', ''])
  })
})

describe('inlineMediaNodeType', () => {
  // An older import marked attached files as inline; "Recover" then put a PDF in
  // the text as a picture, and deleting that broken picture deleted the PDF.
  it.each([
    ['image/heic', 'image'],
    ['video/quicktime', 'video'],
    ['audio/wav', 'audio'],
    ['application/pdf', null],
    ['text/plain', null],
    ['application/octet-stream', null],
  ])('%s is shown as %s', (fileType, node) => {
    expect(inlineMediaNodeType(fileType)).toBe(node)
  })
})
