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
  // An address as another device or an import writes it: text, not a link yet.
  // The Link extension marks it on open, in a transaction of its own.
  const unlink = (node: Y.XmlFragment | Y.XmlText): void => {
    if (node instanceof Y.XmlText) node.format(0, node.length, { link: null })
    else node.toArray().forEach((child) => unlink(child as Y.XmlText))
  }
  unlink(doc.getXmlFragment('default'))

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

  // With an address in the text, the Link extension adds a change to the load.
  it.each(['text', 'see https://example.com'])(
    'never touches what an entry has (%s)',
    async (t) => {
      const old = [p(t), image('blob:tauri://localhost/old'), p('end'), image('/media/old.png')]
      const { editor, found, xml, copy } = open(old)
      const before = xml()
      const updates: Uint8Array[] = []
      copy.on('update', (u: Uint8Array) => updates.push(u))
      await settled()
      // Opening alone takes nothing out.
      expect(before.match(/<image/g)).toHaveLength(2)
      if (t === 'text') expect(updates).toHaveLength(0)
      expect(editor.getHTML().match(/<img/g)).toHaveLength(2)

      editor.commands.insertContentAt(2, 'more ')
      await settled()
      expect(xml().match(/<image/g)).toHaveLength(2)
      // A restored version comes through setContent.
      editor.commands.setContent(
        { type: 'doc', content: [p(t), image('blob:tauri://localhost/older'), p('v1')] },
        { emitUpdate: true },
      )
      await settled()
      expect(xml()).toContain('blob:tauri://localhost/older')
      expect(found).toEqual([])
    },
  )

  it('lets old media be cut and pasted back', async () => {
    const { editor, found, xml } = open([p('x'), image('/media/old.png'), p('y')])
    await settled()
    editor.commands.deleteRange({ from: 3, to: 4 })
    await settled()
    expect(xml()).not.toContain('<image')
    editor.commands.insertContentAt(editor.state.doc.content.size, image('/media/old.png'))
    await settled()
    expect(xml()).toContain('/media/old.png')
    expect(found).toEqual([])
  })

  it('takes an image from another device as it is', async () => {
    const { editor, found, xml, copy } = open([p('x')])
    const peer = new Y.Doc()
    Y.applyUpdate(peer, Y.encodeStateAsUpdate(copy))
    const node = new Y.XmlElement('image')
    node.setAttribute('src', 'blob:tauri://localhost/peer')
    const link = new Y.XmlElement('paragraph')
    link.insert(0, [new Y.XmlText('see https://example.com')])
    peer.getXmlFragment('default').insert(0, [link, node])
    Y.applyUpdate(copy, Y.encodeStateAsUpdate(peer))
    await settled()
    editor.commands.insertContentAt(editor.state.doc.content.size, p('y'))
    await settled()
    expect(xml()).toContain('blob:tauri://localhost/peer')
    expect(found).toEqual([])
  })
})
