import { afterEach, describe, expect, it } from 'vitest'
import { Editor, type JSONContent } from '@tiptap/core'
import Collaboration from '@tiptap/extension-collaboration'
import * as Y from 'yjs'
import { buildSharedExtensions } from '../sharedExtensions'
import { PastedMediaGuard } from './PastedMediaGuard'

const editors: Editor[] = []
afterEach(() => editors.splice(0).forEach((e) => e.destroy()))

const image = (src: string | null, id?: string): JSONContent => ({
  type: 'image',
  attrs: { src, 'data-media-id': id ?? null },
})
const p = (text: string): JSONContent => ({
  type: 'paragraph',
  content: [{ type: 'text', text }],
})

/** An editor on a stored Yjs document, as the app opens an entry. */
function open(stored: JSONContent[]) {
  const doc = new Y.Doc()
  const writer = new Editor({
    extensions: [
      ...buildSharedExtensions(),
      Collaboration.configure({ document: doc, field: 'default' }),
    ],
  })
  writer.commands.setContent({ type: 'doc', content: stored })
  writer.destroy()

  const copy = new Y.Doc()
  Y.applyUpdate(copy, Y.encodeStateAsUpdate(doc))
  const found: string[] = []
  const editor = new Editor({
    extensions: [
      ...buildSharedExtensions(),
      PastedMediaGuard.configure({ onFound: (kind) => found.push(kind) }),
      Collaboration.configure({ document: copy, field: 'default' }),
    ],
  })
  editors.push(editor)
  const xml = () => copy.getXmlFragment('default').toString()
  return { editor, found, xml, copy }
}

const settled = () => new Promise((resolve) => setTimeout(resolve, 0))

describe('PastedMediaGuard', () => {
  it.each(['blob:tauri://localhost/1', 'file:///tmp/a.png', 'webkit-fake-url://1/a.png', null])(
    'keeps an image at %s out of the entry and says so',
    async (src) => {
      const { editor, found, xml } = open([p('before')])
      editor.commands.insertContentAt(editor.state.doc.content.size, [image(src), p('after')])
      await settled()
      expect(xml()).not.toContain('<image')
      expect(editor.getText()).toContain('after')
      expect(found).toEqual(['lost'])
    },
  )

  it('leaves a valid block where the image was the only content', async () => {
    const { editor, xml } = open([p('x')])
    editor.commands.insertContentAt(0, {
      type: 'blockquote',
      content: [image('blob:tauri://localhost/1')],
    })
    await settled()
    expect(xml()).not.toContain('<image')
    expect(() => editor.state.doc.check()).not.toThrow()
  })

  it('keeps stored media, and says that a web picture is only linked', async () => {
    const { editor, found, xml } = open([p('x')])
    editor.commands.insertContentAt(0, image('blob:tauri://localhost/1', 'm1'))
    editor.commands.insertContentAt(0, image('asset://localhost/media/a.png'))
    editor.commands.insertContentAt(0, image('http://asset.localhost/media/a.png'))
    await settled()
    expect(found).toEqual([])
    editor.commands.insertContentAt(0, image('https://example.com/cat.png'))
    await settled()
    expect(found).toEqual(['linked'])
    expect(xml().match(/<image/g)).toHaveLength(4)
  })

  it('never touches what an entry already has, whatever its address', async () => {
    const old = [image('blob:tauri://localhost/old'), p('text'), image('/media/old.png')]
    const { editor, found, xml, copy } = open(old)
    const before = xml()
    const updates: Uint8Array[] = []
    copy.on('update', (u: Uint8Array) => updates.push(u))
    await settled()
    // Opening alone writes nothing.
    expect(updates).toHaveLength(0)
    expect(before.match(/<image/g)).toHaveLength(2)

    editor.commands.insertContentAt(2, 'more ')
    await settled()
    expect(xml().match(/<image/g)).toHaveLength(2)
    // A restored version comes through setContent.
    editor.commands.setContent(
      { type: 'doc', content: [image('blob:tauri://localhost/older'), p('v1')] },
      { emitUpdate: true },
    )
    await settled()
    expect(xml()).toContain('blob:tauri://localhost/older')
    expect(found).toEqual([])
  })

  it('takes an image from another device as it is', async () => {
    const { editor, found, xml, copy } = open([p('x')])
    const peer = new Y.Doc()
    Y.applyUpdate(peer, Y.encodeStateAsUpdate(copy))
    const node = new Y.XmlElement('image')
    node.setAttribute('src', 'blob:tauri://localhost/peer')
    peer.getXmlFragment('default').insert(0, [node])
    Y.applyUpdate(copy, Y.encodeStateAsUpdate(peer))
    await settled()
    editor.commands.insertContentAt(editor.state.doc.content.size, p('y'))
    await settled()
    expect(xml()).toContain('blob:tauri://localhost/peer')
    expect(found).toEqual([])
  })
})
