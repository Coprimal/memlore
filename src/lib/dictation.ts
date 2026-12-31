import type { Editor, EditorEvents, MappablePosition } from '@tiptap/core'
import { isChangeOrigin } from '@tiptap/extension-collaboration'
import type { ResolvedPos } from '@tiptap/pm/model'
import { Selection, TextSelection, type Transaction } from '@tiptap/pm/state'
import { listen } from '@tauri-apps/api/event'
import { errMsg } from './errMsg'
import i18n from './i18n'
import {
  cancelDictation,
  SPEECH_DICTATION_EVENT,
  startDictation,
  stopDictation,
  type SpeechDictationEvent,
} from './tauri'
import { toast } from './toast'

/**
 * Live dictation into one editor. At most one runs in the whole app.
 *
 * Final text goes in where the caret was at the start, also when the document
 * changes meanwhile; focus and scroll never move. The recognised text is
 * private: it is only in the view and in the entry, never in a log or an error.
 */

interface ActiveView {
  state: 'active'
  editor: Editor
  /** `starting`: the microphone or the models are not ready yet. `stopping`: the
   *  user stopped, the last text is still coming. */
  phase: 'starting' | 'running' | 'stopping'
  language: string
  /** The phrase that is not final yet. */
  interim: string
  /** The microphone delivers nothing. */
  noSound: boolean
}

export type DictationView =
  | { state: 'idle' }
  | ActiveView
  /** It ended by itself. */
  | { state: 'notice'; editor: Editor; reason: 'silence' | 'no_sound' }
  | { state: 'error'; editor: Editor; code: string }

export type DictationEndReason =
  /** Another entry, or the control is gone. */
  | 'left'
  | 'read_only'
  /** The second lock or the invisible vault. */
  | 'privacy'
  | 'editor_changed'
  | 'app_lock'
  | 'closing'
  /** Another dictation starts. */
  | 'replaced'

const TOLD_REASONS: readonly DictationEndReason[] = [
  'left',
  'read_only',
  'privacy',
  'editor_changed',
]

const IDLE: DictationView = { state: 'idle' }

/** Transaction meta of a dictated text: the position after it. */
const DICTATED = 'dictated'

export interface DictationOptions {
  editor: Editor
  language: string
  /** `finishActiveDictation` inserted text, and the editor sent no `update`. */
  onPhraseInserted: () => void
}

interface Session extends DictationOptions {
  id: string
  view: ActiveView
  position: MappablePosition
  /** Final texts that wait for the end of an IME composition. */
  held: string[]
  /** The backend is done; this shows once `held` is in the entry. */
  ending: DictationView | null
  /** The user typed or moved the selection since the start. */
  touched: boolean
  unlisten: () => void
}

let active: Session | null = null

// ─── View ───────────────────────────────────────────────────────────────────

let view: DictationView = IDLE
const subscribers = new Set<() => void>()

export function subscribeDictation(subscriber: () => void): () => void {
  subscribers.add(subscriber)
  return () => subscribers.delete(subscriber)
}

/** Idle for an editor that the dictation does not belong to. */
export function dictationViewOf(editor: Editor | null): DictationView {
  return view.state !== 'idle' && view.editor === editor ? view : IDLE
}

/** Whether the microphone may be open or text is still coming, in any editor. */
export function isDictationActive(): boolean {
  return active !== null
}

function show(next: DictationView): void {
  view = next
  subscribers.forEach((subscriber) => subscriber())
}

function patch(session: Session, change: Partial<ActiveView>): void {
  session.view = { ...session.view, ...change }
  show(session.view)
}

/** Clears a notice or an error. */
export function dismissDictationNotice(): void {
  if (!active) show(IDLE)
}

// ─── Text ───────────────────────────────────────────────────────────────────

/** Han, kana, Thai, Lao, Khmer, Myanmar, CJK punctuation and full-width forms. */
const UNSPACED =
  '[\\p{sc=Han}\\p{sc=Thai}\\p{sc=Lao}\\p{sc=Khmer}\\p{sc=Myanmar}\\u3000-\\u30ff\\uff00-\\uff9f]'
const STARTS_UNSPACED = new RegExp(`^${UNSPACED}`, 'u')
const ENDS_UNSPACED = new RegExp(`${UNSPACED}$`, 'u')

/** The start of a block, whitespace, or an opening bracket or quote. A straight
 *  quote opens when nothing but one of these is before it. */
const NO_SPACE_AFTER = /(?:^|[\s\p{Ps}\p{Pi}\u00bf\u00a1])["']?$/u
/** The end of a block, whitespace, or closing punctuation. */
const NO_SPACE_BEFORE = /^(?:["']?(?:$|[\s\p{Pe}\p{Pf}.,;:!?\u2026]))/u

function plainText(text: string): string {
  // The recognizer adds the dots when the speaker stops within a sentence.
  return text
    .replace(/\s+/g, ' ')
    .replace(/ ?(?:\.{3}|\u2026) ?$/, '')
    .trim()
}

function withSpaces(text: string, { parent, parentOffset }: ResolvedPos): string {
  const textOf = (from: number, to: number) =>
    parent.textBetween(from, to, null, (leaf) => (leaf.type.name === 'hardBreak' ? '\n' : '\ufffc'))
  const before = textOf(0, parentOffset)
  const after = textOf(parentOffset, parent.content.size)
  const joinsBefore =
    NO_SPACE_AFTER.test(before) || ENDS_UNSPACED.test(before) || STARTS_UNSPACED.test(text)
  const joinsAfter =
    NO_SPACE_BEFORE.test(after) || STARTS_UNSPACED.test(after) || ENDS_UNSPACED.test(text)
  return `${joinsBefore ? '' : ' '}${text}${joinsAfter ? '' : ' '}`
}

// ─── Position and insertion ─────────────────────────────────────────────────

/** Keeps the position right, and learns whether the user works in the entry. */
function follow(
  session: Session,
  { editor, transaction, appendedTransactions }: EditorEvents['transaction'],
): void {
  if (isChangeOrigin(transaction)) {
    // Undo and remote changes replace the whole document, so nothing can be
    // mapped. Yjs knows the place in the final state.
    session.position = editor.utils.getUpdatedPosition(session.position, transaction).position
    return
  }
  const dictated: number | undefined = transaction.getMeta(DICTATED)
  if (dictated === undefined) {
    session.touched ||= transaction.docChanged || transaction.selectionSet
  }
  const mapped =
    dictated === undefined ? [transaction, ...appendedTransactions] : appendedTransactions
  if (dictated === undefined && !mapped.some((tr) => tr.docChanged)) return
  const position = mapped.reduce(
    (at, tr) => tr.mapping.map(at),
    dictated ?? session.position.position,
  )
  // A new one each time: Collaboration keeps the Yjs side of a mapped position as
  // it was, so an undo would put the next text before this one.
  session.position = editor.utils.createMappablePosition(position)
}

/**
 * Writing into a text node moves the browser's caret in it to its start.
 * ProseMirror repairs that only while the editor has the focus, but WebKit types
 * at that caret also when nothing has it, as after a dialog on Linux.
 */
function dispatchKeepingCaret({ view }: Editor, tr: Transaction): void {
  const domSelection = document.getSelection()
  const repair =
    view.dom.contains(domSelection?.anchorNode ?? null) &&
    !view.dom.contains(document.activeElement)
  view.dispatch(tr)
  const { selection } = view.state
  if (!domSelection || !repair || !(selection instanceof TextSelection)) return
  const anchor = view.domAtPos(selection.anchor)
  const head = view.domAtPos(selection.head)
  // A new caret in an editable element would also take the focus.
  const { contentEditable } = view.dom
  view.dom.contentEditable = 'false'
  // Behind a dialog the editor is inert, and WebKit keeps no working caret in that.
  const inert = view.dom.hasAttribute('inert')
  view.dom.removeAttribute('inert')
  try {
    domSelection.setBaseAndExtent(anchor.node, anchor.offset, head.node, head.offset)
  } finally {
    view.dom.toggleAttribute('inert', inert)
    view.dom.contentEditable = contentEditable
  }
}

/** Returns whether text went in. `silent`: without the `update` event. */
function insert(session: Session, texts: string[], silent = false): boolean {
  const { editor, touched } = session
  const pieces = texts.map(plainText).filter((text) => text !== '')
  if (pieces.length === 0 || editor.isDestroyed) return false

  const { doc, schema, selection, tr } = editor.state
  const { storedMarks } = tr
  let pos = session.position.position
  if (pos > doc.content.size || !doc.resolve(pos).parent.isTextblock) {
    // The place is gone: the end of the entry.
    const { $head } = Selection.atEnd(doc)
    pos = $head.pos
    if (!$head.parent.isTextblock) {
      tr.insert(doc.content.size, schema.nodes.paragraph.create())
      pos = doc.content.size + 1
    }
  }
  // Those are for the next character that the user types.
  if (selection.head !== pos) tr.setStoredMarks(null)
  for (const piece of pieces) {
    const text = withSpaces(piece, tr.doc.resolve(pos))
    tr.insertText(text, pos)
    pos += text.length
  }

  if (selection instanceof TextSelection) {
    // The caret goes along until the user takes it; then it stays before the
    // text, so that a word being typed is not split. A selected range never grows.
    const { anchor, head, empty } = selection
    const move = (at: number, along: boolean) => tr.mapping.map(at, along ? 1 : -1)
    tr.setSelection(
      TextSelection.create(
        tr.doc,
        move(anchor, empty ? !touched : anchor < head),
        move(head, empty ? !touched : head < anchor),
      ),
    )
  }
  if (storedMarks) tr.setStoredMarks(storedMarks)
  if (silent) tr.setMeta('preventUpdate', true)
  dispatchKeepingCaret(editor, tr.setMeta(DICTATED, pos))
  return editor.state.doc !== doc
}

/** Inserts what is held, but never into an IME composition. */
function settle(session: Session): void {
  if (active !== session || session.editor.view.composing) return
  insert(session, session.held.splice(0))
  if (session.ending) close(session, session.ending)
}

// ─── Session ────────────────────────────────────────────────────────────────

/** From here on the session ignores every event and command reply. */
function release(session: Session): void {
  active = null
  session.unlisten()
}

function close(session: Session, last: DictationView): void {
  if (active !== session) return
  release(session)
  show(last)
}

function receive(session: Session, event: SpeechDictationEvent): void {
  if (active !== session || session.ending || event.sessionId !== session.id) return
  const { editor } = session
  const phase = session.view.phase === 'starting' ? 'running' : session.view.phase
  switch (event.kind) {
    case 'partial':
      return patch(session, { phase, interim: event.text })
    case 'noSound':
      return patch(session, { phase, noSound: event.active })
    case 'commit':
      session.held.push(event.text)
      patch(session, { phase, interim: '' })
      return settle(session)
    case 'error':
      session.held.push(session.view.interim)
      session.ending = { state: 'error', editor, code: event.code }
      break
    case 'done':
      session.ending =
        event.reason === 'stopped' ? IDLE : { state: 'notice', editor, reason: event.reason }
  }
  patch(session, { phase: 'stopping', interim: '' })
  settle(session)
}

async function run(session: Session): Promise<void> {
  try {
    const unlisten = await listen<SpeechDictationEvent>(SPEECH_DICTATION_EVENT, ({ payload }) =>
      receive(session, payload),
    )
    if (active !== session) return unlisten()
    const detach = session.unlisten
    session.unlisten = () => {
      detach()
      unlisten()
    }
    // Stopped before the microphone was asked for.
    if (session.view.phase === 'stopping') return close(session, IDLE)
    await startDictation(session.id, session.language)
    if (active === session && session.view.phase === 'starting')
      patch(session, { phase: 'running' })
  } catch (e) {
    const code = errMsg(e)
    const { editor } = session
    close(session, code === 'speech_cancelled' ? IDLE : { state: 'error', editor, code })
  }
}

/** Starts a dictation at the end of the selection, and ends any other one. */
export function beginDictation(options: DictationOptions): void {
  finishActiveDictation('replaced')
  const { editor, language } = options
  if (editor.isDestroyed) return

  const { dom } = editor.view
  const onTransaction = (event: EditorEvents['transaction']) => follow(session, event)
  // Sent before the view goes away, so an insertion still works.
  const onDestroy = () => void finishActiveDictation('editor_changed')
  // ProseMirror still reads the composed text when the event arrives.
  const onCompositionEnd = () => void setTimeout(() => settle(session))
  const session: Session = {
    ...options,
    id: crypto.randomUUID(),
    view: { state: 'active', editor, phase: 'starting', language, interim: '', noSound: false },
    position: editor.utils.createMappablePosition(editor.state.selection.to),
    held: [],
    ending: null,
    touched: false,
    unlisten: () => {
      editor.off('transaction', onTransaction)
      editor.off('destroy', onDestroy)
      dom.removeEventListener('compositionend', onCompositionEnd)
    },
  }
  editor.on('transaction', onTransaction)
  editor.on('destroy', onDestroy)
  dom.addEventListener('compositionend', onCompositionEnd)
  active = session
  show(session.view)
  void run(session)
}

/** The user stops. The text that is still open follows. */
export function stopActiveDictation(): void {
  const session = active
  if (!session || session.view.phase === 'stopping') return
  patch(session, { phase: 'stopping' })
  stopDictation(session.id).catch(() => {
    if (active === session) endNow(session)
  })
}

function endNow(session: Session): void {
  release(session)
  try {
    const inserted = insert(session, [...session.held, session.view.interim], true)
    if (inserted) session.onPhraseInserted()
  } finally {
    // First, and whatever happens: the microphone must not stay open.
    cancelDictation(session.id).catch(() => {})
    show(IDLE)
  }
}

/**
 * The only way the app ends a dictation. Synchronous: the visible phrase is in the
 * entry and `onPhraseInserted` was called when this returns. The editor sends no
 * `update` for it, because that one could reach a panel that already shows
 * another entry. Returns whether a dictation was active.
 */
export function finishActiveDictation(reason: DictationEndReason): boolean {
  if (!active) return false
  endNow(active)
  if (TOLD_REASONS.includes(reason)) {
    toast(i18n.t(`dictation.ended.${reason}`, { ns: 'editor' }), { duration: 4000 })
  }
  return true
}
