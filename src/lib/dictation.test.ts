import { Editor, type JSONContent } from '@tiptap/core'
import Collaboration from '@tiptap/extension-collaboration'
import { yUndoPluginKey } from '@tiptap/y-tiptap'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import * as Y from 'yjs'

type Handler = (event: { payload: SpeechDictationEvent }) => void
const handlers = new Set<Handler>()

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (_name: string, handler: Handler) => {
    handlers.add(handler)
    return () => handlers.delete(handler)
  }),
}))
vi.mock('./tauri', () => ({
  SPEECH_DICTATION_EVENT: 'speech:dictation',
  startDictation: vi.fn(),
  stopDictation: vi.fn(),
  cancelDictation: vi.fn(),
}))
// The node views and their stores are not needed here.
vi.mock('../components/editor/MediaNodeView', () => ({ MediaNodeView: () => null }))
vi.mock('../components/editor/MentionNodeView', () => ({ MentionNodeView: () => null }))

import { buildSharedExtensions } from '../components/editor/sharedExtensions'
import {
  beginDictation,
  dictationViewOf,
  finishActiveDictation,
  stopActiveDictation,
} from './dictation'
import { cancelDictation, startDictation, stopDictation, type SpeechDictationEvent } from './tauri'

const mockStart = vi.mocked(startDictation)
const mockCancel = vi.mocked(cancelDictation)

type Body = SpeechDictationEvent extends infer E
  ? E extends unknown
    ? Omit<E, 'sessionId'>
    : never
  : never

const editors: Editor[] = []

function mount(...paragraphs: string[]) {
  const doc = new Y.Doc()
  const editor = new Editor({
    extensions: [...buildSharedExtensions(), Collaboration.configure({ document: doc })],
  })
  editors.push(editor)
  const content: JSONContent[] = paragraphs.map((text) => ({
    type: 'paragraph',
    ...(text ? { content: [{ type: 'text', text }] } : {}),
  }))
  editor.commands.setContent({ type: 'doc', content })
  return { editor, doc }
}

const lines = (editor: Editor) => {
  const out: string[] = []
  editor.state.doc.forEach((node) => out.push(node.textContent))
  return out
}
const stored = (doc: Y.Doc) => doc.getXmlFragment('default').toString()
const type = (editor: Editor, text: string) =>
  editor.view.dispatch(editor.state.tr.insertText(text))

const tick = () => new Promise((resolve) => setTimeout(resolve))

/** Starts at `caret` and waits until the backend listens. */
async function dictate(editor: Editor, caret: number, onPhraseInserted = () => {}) {
  editor.commands.setTextSelection(caret)
  beginDictation({ editor, language: 'en', onPhraseInserted })
  await tick()
  const sessionId = mockStart.mock.lastCall![0]
  const handler = [...handlers].at(-1)!
  return (event: Body, id = sessionId) =>
    handler({ payload: { sessionId: id, ...event } as SpeechDictationEvent })
}

beforeEach(() => {
  handlers.clear()
  mockStart.mockReset().mockResolvedValue(undefined)
  mockCancel.mockReset().mockResolvedValue(undefined)
  vi.mocked(stopDictation).mockReset().mockResolvedValue(undefined)
})

afterEach(() => {
  finishActiveDictation('closing')
  for (const editor of editors.splice(0)) editor.destroy()
})

describe('dictation', () => {
  it('takes the caret along until the user types there, and never splits the word', async () => {
    const { editor } = mount('Hello')
    const send = await dictate(editor, 6)
    send({ kind: 'commit', text: 'one' })
    type(editor, ' wor')
    send({ kind: 'commit', text: 'two <b>x</b>' })
    type(editor, 'd')
    expect(lines(editor)[0]).toBe('Hello one word two <b>x</b>')
    expect(editor.state.selection.empty && editor.state.selection.from).toBe(15)
  })

  it('does not grow a selection that ends where the text goes in', async () => {
    const { editor } = mount('Hello world')
    const send = await dictate(editor, 6)
    editor.commands.setTextSelection({ from: 1, to: 6 })
    send({ kind: 'commit', text: 'one' })
    const { from, to } = editor.state.selection
    expect([lines(editor)[0], from, to]).toEqual(['Hello one world', 1, 6])
  })

  it('keeps the caret of the browser while a dialog has the focus', async () => {
    const { editor } = mount('Hello')
    const button = document.createElement('button')
    document.body.append(editor.view.dom, button)
    const send = await dictate(editor, 6)
    button.focus()
    // Browsers leave it in the text; jsdom moves it to the button.
    document.getSelection()!.collapse(editor.view.dom.querySelector('p')!.firstChild, 5)
    send({ kind: 'commit', text: 'one' })

    // Where WebKit types when the dialog is gone and nothing has the focus.
    const { anchorNode, anchorOffset } = document.getSelection()!
    expect(editor.view.posAtDOM(anchorNode!, anchorOffset)).toBe(10)
    expect(document.activeElement).toBe(button)
    button.remove()
  })

  it.each([
    [
      'an undo',
      (editor: Editor) => {
        yUndoPluginKey.getState(editor.state).undoManager.stopCapturing()
        editor.view.dispatch(editor.state.tr.insertText('typed', 1))
        editor.commands.undo()
      },
    ],
    [
      'a remote change',
      (_editor: Editor, doc: Y.Doc) => {
        const other = new Y.Doc()
        Y.applyUpdate(other, Y.encodeStateAsUpdate(doc))
        const first = other.getXmlFragment('default').get(0) as Y.XmlElement
        ;(first.get(0) as Y.XmlText).insert(0, 'Oh. ')
        Y.applyUpdate(doc, Y.encodeStateAsUpdate(other))
      },
    ],
  ])('keeps the order of the texts across %s', async (_name, change) => {
    const { editor, doc } = mount('First', 'Hello world')
    const send = await dictate(editor, 13)
    send({ kind: 'commit', text: 'A' })
    change(editor, doc)
    send({ kind: 'commit', text: 'B' })
    expect(lines(editor)[1]).toBe('Hello A B world')
    expect(stored(doc)).toContain('Hello A B world')
  })

  it('goes on at the end of the entry when its paragraph is deleted', async () => {
    const { editor } = mount('First', 'Hello', 'Last')
    const send = await dictate(editor, 13)
    editor.view.dispatch(editor.state.tr.delete(7, 14))
    send({ kind: 'commit', text: 'one' })
    send({ kind: 'commit', text: 'two' })
    expect(lines(editor)).toEqual(['First', 'Last one two'])
  })

  it('takes the last text after a stop, and nothing after the end or of another session', async () => {
    const { editor } = mount('')
    const send = await dictate(editor, 1)
    send({ kind: 'commit', text: 'other' }, 'another session')
    stopActiveDictation()
    send({ kind: 'commit', text: 'Last.' })
    send({ kind: 'done', reason: 'stopped' })
    send({ kind: 'commit', text: 'late' })
    expect(lines(editor)[0]).toBe('Last.')

    const sendNext = await dictate(editor, 6)
    finishActiveDictation('left')
    sendNext({ kind: 'commit', text: 'late' })
    expect(lines(editor)[0]).toBe('Last.')
    expect(handlers.size).toBe(0)
  })

  it('waits for an IME composition, also when the backend is done', async () => {
    const { editor, doc } = mount('')
    const send = await dictate(editor, 1)
    const { dom } = editor.view
    dom.dispatchEvent(new CompositionEvent('compositionstart'))
    expect(editor.view.composing).toBe(true)
    send({ kind: 'commit', text: 'One.' })
    send({ kind: 'partial', text: 'two' })
    send({ kind: 'error', code: 'speech_panicked' })
    expect(lines(editor)[0]).toBe('')

    dom.dispatchEvent(new CompositionEvent('compositionend'))
    await tick()
    expect(stored(doc)).toContain('One. two')
    expect(dictationViewOf(editor)).toEqual({ state: 'error', editor, code: 'speech_panicked' })
  })

  it('keeps the visible phrase at a forced end, without an update event', async () => {
    const { editor, doc } = mount('Hello')
    const onPhraseInserted = vi.fn()
    const send = await dictate(editor, 6, onPhraseInserted)
    const onUpdate = vi.fn()
    editor.on('update', onUpdate)
    stopActiveDictation()
    send({ kind: 'partial', text: 'and then...' })

    expect(finishActiveDictation('app_lock')).toBe(true)
    expect(stored(doc)).toContain('>Hello and then<')
    expect(onPhraseInserted).toHaveBeenCalledTimes(1)
    expect(finishActiveDictation('app_lock')).toBe(false)

    await dictate(editor, 1, onPhraseInserted)
    expect(finishActiveDictation('app_lock')).toBe(true)
    expect(onPhraseInserted).toHaveBeenCalledTimes(1)
    expect(onUpdate).not.toHaveBeenCalled()
    expect(mockCancel).toHaveBeenCalledTimes(2)
  })

  it('keeps the visible phrase when the editor is destroyed', async () => {
    const { editor, doc } = mount('')
    const onPhraseInserted = vi.fn()
    const send = await dictate(editor, 1, onPhraseInserted)
    send({ kind: 'partial', text: 'and then' })
    editor.destroy()
    expect(stored(doc)).toContain('and then')
    expect(onPhraseInserted).toHaveBeenCalledTimes(1)
    expect(mockCancel).toHaveBeenCalledTimes(1)
  })

  it('never opens the microphone after an early end, and ignores a late failure', async () => {
    const { editor } = mount('')
    const begin = () => beginDictation({ editor, language: 'en', onPhraseInserted: () => {} })
    begin()
    finishActiveDictation('left')
    begin()
    stopActiveDictation()
    await tick()
    expect(mockStart).not.toHaveBeenCalled()
    expect(handlers.size).toBe(0)

    let fail = (_code: string) => {}
    mockStart.mockImplementationOnce(() => new Promise((_, reject) => (fail = reject)))
    begin()
    await tick()
    begin()
    await tick()
    fail('microphone_unavailable')
    await tick()
    expect(dictationViewOf(editor)).toMatchObject({ state: 'active', phase: 'running' })
  })

  it.each([
    ['one two', 4, 'x', 'one x two'],
    ['one two', 5, 'x', 'one x two'],
    ['one, two', 4, 'x', 'one x, two'],
    ['("', 3, 'x', '("x'],
    ['He said "yes"', 14, 'x', 'He said "yes" x'],
    ['我用', 3, '电脑。', '我用电脑。'],
    ['我用很多', 3, 'Memlore', '我用Memlore很多'],
  ])('puts the right spaces into %j at %i', async (text, caret, commit, expected) => {
    const { editor } = mount(text)
    const send = await dictate(editor, caret)
    send({ kind: 'commit', text: commit })
    expect(lines(editor)[0]).toBe(expected)
  })
})
