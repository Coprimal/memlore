import { Editor, getSchema, type JSONContent } from '@tiptap/core'
import Collaboration from '@tiptap/extension-collaboration'
import { prosemirrorJSONToYDoc, yDocToProsemirrorJSON } from '@tiptap/y-tiptap'
import { afterEach, describe, expect, it } from 'vitest'
import * as Y from 'yjs'

import desktopSchema from './__fixtures__/desktop-schema.json'
import {
  insertMediaCommand,
  insertTextCommand,
  restoreVersionCommand,
  setContentCommand,
} from './editorCommands'
import { buildMobileExtensions } from './extensions'
import { schemaDifferences, snapshotSchema } from './schemaSnapshot'

// The guards that keep `setContent` (a template) and `restoreVersion` from
// wiping an entry: each refused argument must change neither the Y.Doc nor
// the editor's document (which y-prosemirror writes back on the next edit).
// Same Collaboration-bound harness as openNoMutation.test.ts.

const editors: Editor[] = []
afterEach(() => {
  for (const editor of editors.splice(0)) editor.destroy()
})

const settle = () => new Promise((resolve) => setTimeout(resolve, 20))
const toBase64 = (bytes: Uint8Array) => Buffer.from(bytes).toString('base64')

function textDoc(heading: string, paragraph: string): JSONContent {
  return {
    type: 'doc',
    content: [
      { type: 'heading', attrs: { level: 1 }, content: [{ type: 'text', text: heading }] },
      { type: 'paragraph', content: [{ type: 'text', text: paragraph }] },
    ],
  }
}

const ENTRY = textDoc('My entry', 'Written before the command.')
const VERSION = textDoc('Old version', 'What the entry said then.')
const schema = getSchema(buildMobileExtensions())
const versionDoc = prosemirrorJSONToYDoc(schema, VERSION, 'default')
const versionB64 = toBase64(Y.encodeStateAsUpdate(versionDoc))

const payload = (body: object, onlyIfEmpty: boolean) => JSON.stringify({ ...body, onlyIfEmpty })

// `restoreVersion` also returns whether it applied (native shows a failure).
type Run = (editor: Editor) => boolean | void
// Each command on an entry with a body: `null` expects the Y.Doc untouched,
// a document expects the fragment to become exactly it.
const cases: [name: string, run: Run, expected: JSONContent | null][] = [
  [
    'onlyIfEmpty on a non-empty entry is ignored',
    (e) => setContentCommand(e, payload({ kind: 'html', html: '<h2>Today</h2>' }, true)),
    null,
  ],
  [
    'a doc the schema cannot hold is refused whole',
    (e) => {
      const doc = { type: 'doc', content: [{ type: 'notANode' }] }
      setContentCommand(e, payload({ kind: 'doc', doc }, false))
    },
    null,
  ],
  [
    'a blank html body is ignored',
    (e) => setContentCommand(e, payload({ kind: 'html', html: ' \n ' }, false)),
    null,
  ],
  [
    'restoreVersion of bytes that are not a Yjs update is ignored',
    (e) => restoreVersionCommand(e, toBase64(new TextEncoder().encode('not a yjs update'))),
    null,
  ],
  [
    'restoreVersion of a version with an empty document is refused',
    (e) => restoreVersionCommand(e, toBase64(Y.encodeStateAsUpdate(new Y.Doc()))),
    null,
  ],
  // Positive controls: the harness sees a write when one is allowed.
  [
    'a valid doc replaces the body',
    (e) => setContentCommand(e, payload({ kind: 'doc', doc: VERSION }, false)),
    VERSION,
  ],
  ['restoreVersion reproduces the version', (e) => restoreVersionCommand(e, versionB64), VERSION],
]

describe('editor commands', () => {
  it.each(cases)('%s', async (_name, run, expected) => {
    const doc = prosemirrorJSONToYDoc(schema, ENTRY, 'default')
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
    // y-prosemirror renders the Y.Doc into the editor in a macrotask: until
    // then `editor.isEmpty` would describe the blank initial document.
    await settle()
    expect(editor.isEmpty).toBe(false)

    const before = yDocToProsemirrorJSON(doc, 'default')
    const shown = editor.getJSON()
    const stateVector = Y.encodeStateVector(doc)
    const updates: Uint8Array[] = []
    doc.on('update', (update: Uint8Array) => updates.push(update))

    const result = run(editor)
    await settle()

    if (typeof result === 'boolean') expect(result).toBe(expected !== null)

    if (expected === null) {
      expect(updates).toHaveLength(0)
      expect(Y.encodeStateVector(doc)).toEqual(stateVector)
      expect(yDocToProsemirrorJSON(doc, 'default')).toEqual(before)
      // y-prosemirror holds back a document equal to the empty one until the
      // first local edit, so a wipe shows in the editor before the Y.Doc.
      expect(editor.getJSON()).toEqual(shown)
    } else {
      expect(updates.length).toBeGreaterThan(0)
      expect(yDocToProsemirrorJSON(doc, 'default')).toEqual(expected)
    }
  })

  // Frozen format: what the engine writes for a media node (`push_media_node`
  // in yjs_doc.rs) is an empty `src` and the id. A URL here would sync to every
  // device. The entry ends with such a node, which each insert must keep.
  it('insert_media_writes_desktop_shaped_nodes_with_no_url', async () => {
    const doc = prosemirrorJSONToYDoc(schema, ENTRY, 'default')
    const existing = new Y.XmlElement('image')
    existing.setAttribute('src', '')
    existing.setAttribute('data-media-id', 'existing')
    const fragment = doc.getXmlFragment('default')
    fragment.push([existing])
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
    await settle()
    const updates: Uint8Array[] = []
    doc.on('update', (update: Uint8Array) => updates.push(update))
    const insert = (items: unknown) => insertMediaCommand(editor, JSON.stringify(items))

    // Nothing usable: no write at all.
    const refused = [{ mediaId: '', kind: 'image' }, { mediaId: 7, kind: 'image' }, null]
    expect(insert([])).toBe(0)
    expect(insert([...refused, { mediaId: 'pdf', kind: 'file' }])).toBe(0)
    expect(insertMediaCommand(editor, 'not json')).toBe(0)
    expect(updates).toHaveLength(0)

    // No focus: at the end, after the media that is already there.
    expect(editor.isFocused).toBe(false)
    const photo = { mediaId: 'photo', kind: 'image' }
    const clip = { mediaId: 'clip', kind: 'video' }
    const memo = { mediaId: 'memo', kind: 'audio' }
    expect(insert([photo, ...refused, clip, memo])).toBe(3)

    // Focus, with the first inserted node selected: after it, not over it.
    editor.view.focus()
    expect(editor.isFocused).toBe(true)
    let photoAt = -1
    editor.state.doc.descendants((node, pos) => {
      if (node.attrs['data-media-id'] === 'photo') photoAt = pos
    })
    editor.commands.setNodeSelection(photoAt)
    expect(insert([{ mediaId: 'second', kind: 'image' }])).toBe(1)
    await settle()

    const media = fragment
      .toArray()
      .filter((node) => node instanceof Y.XmlElement)
      .filter((node) => ['image', 'video', 'audio'].includes(node.nodeName))
    expect(media.map((node) => [node.nodeName, node.getAttribute('data-media-id')])).toEqual([
      ['image', 'existing'],
      ['image', 'photo'],
      ['image', 'second'],
      ['video', 'clip'],
      ['audio', 'memo'],
    ])
    for (const node of media) {
      const { src, 'data-media-id': _id, ...rest } = node.getAttributes()
      expect(src).toBe('')
      // y-prosemirror also writes a default that is not null (`data-align`).
      const defaults = schema.nodes[node.nodeName].spec.attrs ?? {}
      for (const [name, value] of Object.entries(rest)) expect(value).toBe(defaults[name].default)
    }
    // The text before the media is untouched.
    expect(yDocToProsemirrorJSON(doc, 'default').content.slice(0, 2)).toEqual(ENTRY.content)

    const encoded = new TextDecoder('latin1').decode(Y.encodeStateAsUpdate(doc))
    for (const written of [encoded, JSON.stringify(editor.getJSON())]) {
      expect(written).toContain('data-media-id')
      expect(written).not.toMatch(/(data|file|blob|https?):/)
    }
    expect(schemaDifferences(desktopSchema.schema, snapshotSchema(editor.schema))).toEqual([])
  })

  // A key press replaces the selection: a photo the insert left selected would
  // go with the next character, and then its row and its file. The character goes
  // into an empty line right below the media, never into text that was there.
  it.each([
    { caret: 'at the end of a text paragraph', emptyLast: false, focused: true },
    { caret: 'in an empty paragraph', emptyLast: true, focused: true },
    { caret: 'nowhere (no focus)', emptyLast: false, focused: false },
    { caret: 'above a text paragraph', emptyLast: false, focused: true, above: true },
  ])('typing_after_insert_media_keeps_the_media, caret $caret', async ({ emptyLast, focused, above }) => {
    const content = [...(ENTRY.content ?? []), ...(emptyLast ? [{ type: 'paragraph' }] : [])]
    const doc = prosemirrorJSONToYDoc(schema, { type: 'doc', content }, 'default')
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
    await settle()
    if (focused) {
      editor.view.focus()
      // Inside the last block of ENTRY, inside the empty one after it, or inside its heading.
      const blocks = above ? 1 : content.length
      const sizes = editor.state.doc.children.slice(0, blocks).map((node) => node.nodeSize)
      editor.commands.setTextSelection(sizes.reduce((sum, size) => sum + size, 0) - 1)
      expect(editor.state.selection.$from.parent.childCount).toBe(emptyLast ? 0 : 1)
    }
    expect(editor.isFocused).toBe(focused)

    const items = [
      { mediaId: 'photo', kind: 'image' },
      { mediaId: 'clip', kind: 'video' },
    ]
    expect(insertMediaCommand(editor, JSON.stringify(items))).toBe(2)
    editor.view.dispatch(editor.state.tr.insertText('x'))
    await settle()

    const blocks: JSONContent[] = yDocToProsemirrorJSON(doc, 'default').content
    const written = blocks.map((node) => node.attrs?.['data-media-id'] ?? node.content?.[0].text)
    const [heading, paragraph] = ['My entry', 'Written before the command.']
    // No `undefined`: an empty line that was there is used, not joined by a second one.
    expect(written).toEqual(
      above
        ? [heading, 'photo', 'clip', 'x', paragraph]
        : [heading, paragraph, 'photo', 'clip', 'x'],
    )
  })

  // Dictated text may only add text: what is selected stays, markup is not read.
  // `|` is typed afterwards, so it stands where the caret was left.
  const [HEADING, PARAGRAPH] = ENTRY.content ?? []
  const PHOTO = { type: 'image', attrs: { src: '', 'data-media-id': 'photo' } }
  const RULE = { type: 'horizontalRule' }
  it.each([
    {
      name: 'a space after a word, markup as it is',
      content: [HEADING, PARAGRAPH],
      select: (e: Editor) => e.commands.setTextSelection(9),
      text: '<b>one</b>\u0000 # two ',
      expected: [
        ['heading', 'My entry <b>one</b> # two|'],
        ['paragraph', 'Written before the command.'],
      ],
    },
    {
      name: 'no space at the start of a line, one before the next word',
      content: [HEADING, PARAGRAPH],
      select: (e: Editor) => e.commands.setTextSelection(1),
      text: 'spoken',
      expected: [
        ['heading', 'spoken |My entry'],
        ['paragraph', 'Written before the command.'],
      ],
    },
    {
      name: 'after a selected range',
      content: [HEADING, PARAGRAPH],
      select: (e: Editor) => e.commands.setTextSelection({ from: 1, to: 3 }),
      text: 'spoken',
      expected: [
        ['heading', 'My spoken| entry'],
        ['paragraph', 'Written before the command.'],
      ],
    },
    {
      name: 'below a selected photo',
      content: [HEADING, PHOTO, PARAGRAPH],
      select: (e: Editor) => e.commands.setNodeSelection(10),
      text: 'spoken',
      expected: [
        ['heading', 'My entry'],
        ['image', ''],
        ['paragraph', 'spoken |Written before the command.'],
      ],
    },
    {
      name: 'at the end when the place is in no text block',
      content: [HEADING, RULE, PARAGRAPH],
      select: (e: Editor) => e.commands.setNodeSelection(10),
      text: 'spoken',
      expected: [
        ['heading', 'My entry'],
        ['horizontalRule', ''],
        ['paragraph', 'Written before the command.'],
        ['paragraph', 'spoken|'],
      ],
    },
  ])('insert_text_only_adds_text, $name', async ({ content, select, text, expected }) => {
    const doc = prosemirrorJSONToYDoc(schema, { type: 'doc', content }, 'default')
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
    await settle()
    expect(select(editor)).toBe(true)

    expect(insertTextCommand(editor, ' \n ')).toBe(false)
    expect(insertTextCommand(editor, text)).toBe(true)
    // The focus would raise the keyboard.
    expect(editor.isFocused).toBe(false)
    editor.view.dispatch(editor.state.tr.insertText('|'))
    await settle()

    const written = schema.nodeFromJSON(yDocToProsemirrorJSON(doc, 'default'))
    written.check()
    expect(written.children.map((node) => [node.type.name, node.textContent])).toEqual(expected)
    expect(schemaDifferences(desktopSchema.schema, snapshotSchema(editor.schema))).toEqual([])
  })
})
