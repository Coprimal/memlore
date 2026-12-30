import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { Editor, getSchema, type JSONContent } from '@tiptap/core'
import Collaboration from '@tiptap/extension-collaboration'
import { ySyncPluginKey } from '@tiptap/y-tiptap'
import { afterEach, describe, expect, it, vi } from 'vitest'
import * as Y from 'yjs'

import type { MediaPreview } from '../modules/memlore-core'
import desktopSchema from './__fixtures__/desktop-schema.json'
import vaultFixture from './__fixtures__/desktop-vault-yjs.json'
import { buildMobileExtensions } from './extensions'
import { resetMedia } from './mediaNodeView'
import { schemaDifferences, snapshotSchema } from './schemaSnapshot'

// Safety contract 4 (plan phase 15.3, test 2): the mobile editor must never
// mutate an entry document just by opening it. y-prosemirror rewrites the
// Y.Doc whenever the editor schema cannot hold what it reads, so this also
// guards the schema parity with desktop.

const RICH_ENTRY = resolve(
  __dirname,
  '../../src-tauri/crates/memlore-engine/tests/fixtures/apple-journal/expected/rich-entry.update.bin',
)

const editors: Editor[] = []
afterEach(() => {
  for (const editor of editors.splice(0)) editor.destroy()
  vi.unstubAllGlobals()
})

function fromBase64(b64: string): Uint8Array {
  return new Uint8Array(Buffer.from(b64, 'base64'))
}

/** Every node and mark type in a ProseMirror JSON tree. */
function contentTypes(node: JSONContent, out = new Set<string>()): Set<string> {
  if (node.type) out.add(node.type)
  for (const mark of node.marks ?? []) out.add(mark.type)
  for (const child of node.content ?? []) contentTypes(child, out)
  return out
}

/** Stubs `IntersectionObserver`; the returned function says every node is near the screen. */
function fakeObserver(): () => void {
  let scrollNear = () => {}
  vi.stubGlobal(
    'IntersectionObserver',
    class {
      constructor(callback: (entries: { isIntersecting: boolean }[]) => void) {
        const previous = scrollNear
        scrollNear = () => {
          previous()
          callback([{ isIntersecting: true }])
        }
      }
      observe() {}
      disconnect() {}
    },
  )
  return () => scrollNear()
}

// Each document with the node and mark types the editor must render from it.
const documents: [name: string, bytes: Uint8Array, expectedTypes: string[]][] = [
  [
    'Apple Journal rich entry',
    new Uint8Array(readFileSync(RICH_ENTRY)),
    [
      ...['paragraph', 'heading', 'bulletList', 'listItem', 'image'],
      ...['bold', 'italic', 'underline', 'strike', 'highlight', 'link'],
    ],
  ],
  ['empty body written by create_entry', fromBase64(vaultFixture.created_empty), ['paragraph']],
  ...Object.entries(vaultFixture.entries).map(
    ([id, b64]): [string, Uint8Array, string[]] => [
      `desktop-vault.v1 entry ${id} (Y.Text "content", no fragment)`,
      fromBase64(b64),
      ['paragraph'],
    ],
  ),
]

describe('mobile editor', () => {
  it('has exactly the desktop schema (node, mark and attribute names and defaults)', () => {
    const mobile = snapshotSchema(getSchema(buildMobileExtensions()))
    expect(schemaDifferences(desktopSchema.schema, mobile)).toEqual([])
  })

  it.each(documents)('opening never mutates the document: %s', async (_name, bytes, types) => {
    const doc = new Y.Doc()
    Y.applyUpdate(doc, bytes)
    const fragment = doc.getXmlFragment('default')
    const stateVector = Y.encodeStateVector(doc)
    const xml = fragment.toString()
    const updates: Uint8Array[] = []
    doc.on('update', (update: Uint8Array) => updates.push(update))

    const element = document.createElement('div')
    document.body.appendChild(element)
    const editor = new Editor({
      element,
      extensions: [
        ...buildMobileExtensions(),
        Collaboration.configure({ document: doc, field: 'default' }),
      ],
    })
    editors.push(editor)
    // y-prosemirror renders the Y.Doc into the editor in a macrotask.
    await new Promise((resolve) => setTimeout(resolve, 20))

    // Positive control: the binding exists and rendered the document.
    expect(ySyncPluginKey.getState(editor.state)?.binding).toBeTruthy()
    const rendered = contentTypes(editor.getJSON())
    for (const type of types) expect(rendered).toContain(type)

    expect(updates).toHaveLength(0)
    expect(Y.encodeStateVector(doc)).toEqual(stateVector)
    expect(fragment.toString()).toBe(xml)
  })

  // A picture lives in the node view's DOM only: a data URL in the Yjs document
  // would sync to every device. happy-dom has no layout, so a fake observer
  // says when a node is near the screen.
  it('resolving_media_never_changes_the_y_doc', async () => {
    const scrollNear = fakeObserver()
    // The fixture holds one image (`media-1`); the rest is added to this copy
    // the way the engine writes a media node: an empty `src` and the id.
    const doc = new Y.Doc()
    Y.applyUpdate(doc, new Uint8Array(readFileSync(RICH_ENTRY)))
    const fragment = doc.getXmlFragment('default')
    const added = [
      ['image', 'no-picture'],
      ['image', 'unreachable'],
      ['video', 'clip'],
      ['audio', 'memo'],
    ].map(([name, id]) => {
      const element = new Y.XmlElement(name)
      element.setAttribute('src', '')
      element.setAttribute('data-media-id', id)
      return element
    })
    fragment.push(added)
    const state = Y.encodeStateAsUpdate(doc)
    const xml = fragment.toString()
    const updates: Uint8Array[] = []
    doc.on('update', (update: Uint8Array) => updates.push(update))

    const picture = 'data:image/jpeg;base64,AAAA'
    const size = { width: 400, height: 300 }
    const previews: Record<string, MediaPreview> = {
      'media-1': { dataUrl: picture, source: 'file', kind: 'image', ...size },
      'no-picture': { dataUrl: null, source: 'none', kind: 'image', ...size },
      clip: { dataUrl: picture, source: 'thumbnail', kind: 'video', ...size },
      memo: { dataUrl: null, source: 'none', kind: 'audio', width: null, height: null },
    }
    const loadMedia = vi.fn(async (mediaId: string) => {
      if (!previews[mediaId]) throw new Error('unreachable')
      return previews[mediaId]
    })
    const element = document.createElement('div')
    document.body.appendChild(element)
    const editor = new Editor({
      element,
      extensions: [
        ...buildMobileExtensions({ loadMedia }),
        Collaboration.configure({ document: doc, field: 'default' }),
      ],
    })
    editors.push(editor)
    await new Promise((resolve) => setTimeout(resolve, 20))
    expect(loadMedia).not.toHaveBeenCalled()
    scrollNear()
    await new Promise((resolve) => setTimeout(resolve, 20))

    // Positive control: every node asked for its media.
    expect(loadMedia.mock.calls.flat().sort()).toEqual(
      ['media-1', 'no-picture', 'unreachable', 'clip', 'memo'].sort(),
    )

    expect(updates).toHaveLength(0)
    expect(Y.encodeStateAsUpdate(doc)).toEqual(state)
    expect(fragment.toString()).toBe(xml)
    expect(JSON.stringify(editor.getJSON())).not.toContain('data:image')
    expect(schemaDifferences(desktopSchema.schema, snapshotSchema(editor.schema))).toEqual([])

    // Positive control: both pictures did arrive.
    const shown = [...editor.view.dom.querySelectorAll('img')].map((img) => img.src)
    expect(shown).toEqual([picture, picture])
  })

  // A re-lock hides media at once: the pictures go, and an answer native gave
  // before the lock must not paint after it.
  it('a_lock_change_drops_media_pictures_and_late_answers', async () => {
    const scrollNear = fakeObserver()
    const doc = new Y.Doc()
    Y.applyUpdate(doc, new Uint8Array(readFileSync(RICH_ENTRY)))
    const clip = new Y.XmlElement('video')
    clip.setAttribute('src', '')
    clip.setAttribute('data-media-id', 'clip')
    doc.getXmlFragment('default').push([clip])
    const state = Y.encodeStateAsUpdate(doc)
    const updates: Uint8Array[] = []
    doc.on('update', (update: Uint8Array) => updates.push(update))

    const preview: MediaPreview = {
      dataUrl: 'data:image/jpeg;base64,AAAA',
      source: 'file',
      kind: 'image',
      width: 400,
      height: 300,
    }
    let answerLate!: (preview: MediaPreview) => void
    const pending = new Promise<MediaPreview>((resolve) => (answerLate = resolve))
    let hidden = false
    const loadMedia = vi.fn(async (mediaId: string) => {
      if (hidden) throw new Error('hidden')
      return mediaId === 'clip' ? pending : preview
    })
    const element = document.createElement('div')
    document.body.appendChild(element)
    const editor = new Editor({
      element,
      extensions: [
        ...buildMobileExtensions({ loadMedia }),
        Collaboration.configure({ document: doc, field: 'default' }),
      ],
    })
    editors.push(editor)
    const pictures = () => editor.view.dom.querySelectorAll('img[src^="data:"]').length
    const states = () =>
      [...editor.view.dom.querySelectorAll<HTMLElement>('.memlore-media')].map(
        (media) => media.dataset.state,
      )
    await new Promise((resolve) => setTimeout(resolve, 20))
    scrollNear()
    await new Promise((resolve) => setTimeout(resolve, 20))
    // Positive control: one picture shows, the other load is still pending.
    expect(pictures()).toBe(1)
    expect(states()).toEqual(['picture', 'loading'])

    hidden = true
    resetMedia()
    expect(pictures()).toBe(0)
    await new Promise((resolve) => setTimeout(resolve, 20))
    // Both asked again and were refused.
    expect(loadMedia).toHaveBeenCalledTimes(4)
    expect(states()).toEqual(['error', 'error'])

    answerLate({ ...preview, kind: 'video' })
    await new Promise((resolve) => setTimeout(resolve, 20))
    expect(pictures()).toBe(0)
    expect(states()).toEqual(['error', 'error'])

    expect(updates).toHaveLength(0)
    expect(Y.encodeStateAsUpdate(doc)).toEqual(state)
  })
})
