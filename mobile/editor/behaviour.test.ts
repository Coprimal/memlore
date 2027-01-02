import { Editor } from '@tiptap/core'
import { EditorState, NodeSelection, TextSelection } from '@tiptap/pm/state'
import { afterEach, describe, expect, it } from 'vitest'

import { leaveSelectedMedia } from './behaviour'
import { buildMobileExtensions } from './extensions'

// A paste must not replace a selected photo.

const editors: Editor[] = []
afterEach(() => {
  for (const editor of editors.splice(0)) editor.destroy()
})

const IMAGE = { type: 'image', attrs: { src: '', 'data-media-id': 'photo' } }
const words = (type: 'paragraph' | 'heading') => ({ type, content: [{ type: 'text', text: 'after' }] })

describe('leaveSelectedMedia', () => {
  it.each([
    { after: 'a paragraph', rest: [words('paragraph')], next: 'paragraph', added: 0 },
    // The paragraph at the end keeps StarterKit's trailing node out of the count.
    {
      after: 'a heading',
      rest: [words('heading'), words('paragraph')],
      next: 'heading',
      added: 1,
    },
    { after: 'nothing', rest: [], next: undefined, added: 1 },
  ])('keeps a selected image followed by $after', ({ rest, next, added }) => {
    const element = document.createElement('div')
    document.body.appendChild(element)
    const editor = new Editor({
      element,
      extensions: buildMobileExtensions(),
      content: { type: 'doc', content: [IMAGE, ...rest] },
      editorProps: { handleScrollToSelection: () => true }, // no layout here
    })
    editors.push(editor)
    // A new state: any transaction would add StarterKit's trailing paragraph after a last image.
    const { view } = editor
    const { doc: opened, plugins } = view.state
    const selected = NodeSelection.create(opened, 0)
    view.updateState(EditorState.create({ doc: opened, selection: selected, plugins }))
    const before = view.state.doc
    expect(view.state.selection).toBeInstanceOf(NodeSelection)
    expect((view.state.selection as NodeSelection).node.type.name).toBe('image')
    expect(view.state.selection.$to.nodeAfter?.type.name).toBe(next)

    leaveSelectedMedia(view)

    const { doc, selection } = view.state
    expect(doc.firstChild).toBe(before.firstChild)
    expect(doc.childCount).toBe(before.childCount + added)
    expect(selection).toBeInstanceOf(TextSelection)
    expect(selection.empty).toBe(true)
    expect(selection.$from.parent.type.name).toBe('paragraph')
    expect(selection.from).toBe(doc.firstChild!.nodeSize + 1)
    // What followed the image still does, after the caret's paragraph.
    if (next) expect(doc.child(1 + added)).toBe(before.child(1))
  })
})
