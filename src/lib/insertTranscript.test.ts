import { afterEach, describe, expect, it } from 'vitest'
import { Editor, type JSONContent } from '@tiptap/core'
import Collaboration from '@tiptap/extension-collaboration'
import * as Y from 'yjs'
import { buildSharedExtensions } from '../components/editor/sharedExtensions'
import { insertTranscript } from './insertTranscript'

const p = (text?: string): JSONContent => ({
  type: 'paragraph',
  ...(text ? { content: [{ type: 'text', text }] } : {}),
})

const editors: Editor[] = []

function mount(content: JSONContent[]) {
  const editor = new Editor({
    extensions: [
      ...buildSharedExtensions(),
      Collaboration.configure({ document: new Y.Doc(), field: 'default' }),
    ],
  })
  editors.push(editor)
  editor.commands.setContent({ type: 'doc', content })
  return editor
}

function blocks(editor: Editor) {
  const out: string[][] = []
  editor.state.doc.forEach((node) => out.push([node.type.name, node.textContent]))
  return out
}

afterEach(() => {
  for (const e of editors.splice(0)) e.destroy()
})

describe('insertTranscript', () => {
  it('adds plain paragraphs at the end and leaves the caret alone', () => {
    const editor = mount([p('hello world'), p()])
    editor.commands.setTextSelection(4)

    insertTranscript(editor, ' <b>one</b> & two \n\n\nthree\n')

    expect(blocks(editor)).toEqual([
      ['paragraph', 'hello world'],
      ['paragraph', '<b>one</b> & two'],
      ['paragraph', 'three'],
      ['paragraph', ''],
    ])
    expect(editor.state.selection.empty && editor.state.selection.from).toBe(4)
  })

  it('goes after a last block that is not an empty paragraph', () => {
    const editor = mount([p('hello')])
    insertTranscript(editor, 'one')
    expect(blocks(editor).slice(0, 2)).toEqual([
      ['paragraph', 'hello'],
      ['paragraph', 'one'],
    ])
  })

  it('does nothing without text', () => {
    const editor = mount([p('hello')])
    const before = editor.state.doc
    insertTranscript(editor, ' \n ')
    expect(editor.state.doc).toBe(before)
  })
})
