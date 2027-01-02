'use dom'

import { Editor, type EditorEvents, getSchema, type JSONContent } from '@tiptap/core'
import Collaboration from '@tiptap/extension-collaboration'
import { yDocToProsemirrorJSON } from '@tiptap/y-tiptap'
import { useDOMImperativeHandle, type DOMProps } from 'expo/dom'
import { useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type Ref } from 'react'
import * as Y from 'yjs'

import type { MediaPreview } from '../modules/memlore-core'
import {
  OPEN_TIMING,
  type OpenMarks,
  type OpenTiming,
  startOpenTiming,
} from '../src/lib/openTiming'
import desktopSchema from './__fixtures__/desktop-schema.json'
import { EditorBehaviour, watchTop } from './behaviour'
import { installContentPolicy, safeExternalUrl, setLinkHandler } from './contentPolicy'
import {
  fromBase64,
  insertMediaCommand,
  insertTextCommand,
  restoreVersionCommand,
  setContentCommand,
} from './editorCommands'
import { EDITOR_CSS } from './editorCss'
import { fontFaceCss, fontsLoaded } from './editorFonts'
import { buildMobileExtensions } from './extensions'
import {
  installMediaTaps,
  MEDIA_CSS,
  resetMedia,
  type MediaHost,
  type MediaLabels,
  type MediaSize,
} from './mediaNodeView'
import { schemaDifferences, snapshotSchema } from './schemaSnapshot'

/** Desktop `AUTO_SAVE_DEBOUNCE_MS` (EditorPanel.tsx). */
const SAVE_DEBOUNCE_MS = 1500
/** Desktop `previewText = contentText.slice(0, 150)` (EditorPanel.tsx). */
const PREVIEW_LENGTH = 150
/** At most one `onFormatState` per this interval while typing or moving the caret. */
const FORMAT_STATE_THROTTLE_MS = 100
/** At most one `onActivity` per this interval while the document changes. */
const ACTIVITY_THROTTLE_MS = 10_000

/** Timing build only (openTiming.ts). The imports above are evaluated by now. */
const timing = OPEN_TIMING ? startOpenTiming('web.editorModule') : null

// Before the editor mounts and renders any media node (see contentPolicy.ts).
installContentPolicy()

/** What the native toolbar shows as active. */
export type Format =
  | 'bold'
  | 'italic'
  | 'strike'
  | 'highlight'
  | 'heading'
  | 'bulletList'
  | 'orderedList'
  | 'taskList'
  | 'blockquote'
  | 'link'

export type FormatState = {
  /** `heading` is level 2 only, the level the toolbar toggles. */
  active: Record<Format, boolean>
  focused: boolean
  /** The link under the caret, to prefill the link prompt; `null` when none. */
  linkHref: string | null
}

export type EditorCommand =
  | Exclude<Format, 'link'>
  | 'setLink'
  | 'focusEnd'
  | 'blur'
  | 'setContent'
  | 'restoreVersion'
  | 'insertMedia'
  | 'insertText'

/**
 * Native calls `flush()`; the DOM side answers with `onFlushed` once the save
 * is done. `exec` runs a toolbar command (a no-op unless editable); `arg` is
 * the URL for `setLink`, where '' removes the link, a JSON
 * `SetContentPayload` (templateBody.ts) for `setContent`, a version's Yjs
 * state (base64) for `restoreVersion`, which answers with `onRestored`, and a
 * JSON array of `InsertMediaItem` (editorCommands.ts) for `insertMedia`: a
 * `flush()` right after it saves the new nodes. For `insertText` it is dictated
 * plain text, which waits for the end of an IME composition or the next
 * `flush()`. Invalid arguments do nothing.
 */
export type EntryEditorHandle = {
  flush: () => void
  exec(cmd: EditorCommand, arg?: string): void
}

/**
 * The same handle as the DOM side receives it: any JSON value from native,
 * checked before use. Both `exec`s use method syntax (bivariant parameters),
 * so the screen's `Ref<EntryEditorHandle>` still fits.
 */
type BridgeHandle = {
  flush: () => void
  exec(cmd?: unknown, arg?: unknown): void
}

/** Theme tokens for the media nodes: CSS colours, and the corner radius in px. */
export type MediaTheme = {
  /** The box behind a picture, the placeholder and the audio pill. */
  surface: string
  /** The text on `surface`. */
  text: string
  /** The play badge's disc and its icon. */
  badge: string
  badgeIcon: string
  radius: number
}

/** Theme tokens for the entry's text (editorCss.ts): font families, CSS colours, two sizes in px. */
export type EditorTheme = {
  fontFamily: string
  headingFontFamily: string
  /** The page loads the family's files itself; if not, both are CSS names of what is there. */
  fontEmbedded: boolean
  /** Of the body, with the phone's text size in it; headings and media labels follow it. */
  fontSize: number
  text: string
  /** List markers, done tasks, the edge of an unticked checkbox and the hint of an empty entry. */
  muted: string
  /** Behind the text. */
  page: string
  link: string
  selection: string
  /** The caret and a ticked checkbox. */
  accent: string
  /** The tick on `accent`. */
  tick: string
  highlight: string
  quoteBar: string
  quoteText: string
  /** Behind inline code, code blocks and table headers, and in an unticked checkbox. */
  code: string
  /** Horizontal rules, and the borders of code blocks and tables. */
  rule: string
  /** Of code blocks. */
  radius: number
}

/** Texts of the editor itself, from native: there is no `t()` in the page. */
export type EditorLabels = {
  /** What VoiceOver calls the text being written; only an editable one is named. */
  body?: string
  /** Above an entry that only opens read-only here; English when absent. */
  readOnly?: string
  /** Shown in an empty text that can be written; nothing when absent. */
  hint?: string
}

interface Props {
  /** The entry's Yjs full state (base64); '' for an entry with no body yet. */
  initialStateB64: string
  /**
   * Debounced save: the FULL state (`Y.encodeStateAsUpdate`, base64), never an
   * incremental update, plus the search text and the preview, computed like
   * the desktop editor.
   */
  onUpdate: (fullStateB64: string, contentText: string, previewText: string) => Promise<void>
  /** Called after each `flush()`: any pending save has completed (or failed). */
  onFlushed: () => Promise<void>
  /**
   * Once, when the document is in the DOM and its font loaded: native can drop its placeholder.
   * `editable` is false when the entry opened read-only (asked for, or the
   * unsafe fallback), so native can lock its own fields too. `marks` only in a
   * timing build (openTiming.ts).
   */
  onReady: (editable: boolean, marks?: OpenMarks) => Promise<void>
  /** Throttled, and only when it changed; editable mode only. */
  onFormatState: (state: FormatState) => Promise<void>
  /** A tap on a link, only for an absolute http(s) or mailto URL; nothing navigates here. */
  onLinkPress: (url: string) => Promise<void>
  /**
   * After each `restoreVersion` in editable mode: false when it was refused
   * (bytes that do not decode, an empty or invalid document); the entry is
   * then unchanged. Read-only modes never answer: native checks `editable`.
   */
  onRestored: (ok: boolean) => Promise<void>
  /**
   * The document changed (editable mode): at once, then at most every 10 s,
   * so typing with no pause still counts as activity for the second lock's
   * idle re-lock (the save runs only after a pause).
   */
  onActivity?: () => Promise<void>
  /**
   * While writing: true when the user pulls the text back to its top, false when it has left the
   * top again. Only these edges cross, never a scroll position.
   */
  onTop?: (atTop: boolean) => Promise<void>
  /**
   * A media node's picture, asked for when the node comes near the screen. The
   * answer is only drawn, never written to the document. Without it, media
   * nodes stay placeholders.
   */
  loadMedia?: (mediaId: string) => Promise<MediaPreview>
  /** A tap on a media node. Native shows a failure; a rejection is ignored here. */
  openMedia?: (mediaId: string) => Promise<void>
  /** Read once, when the editor mounts; English when absent. */
  mediaLabels?: MediaLabels
  /** `body` is read once, when the editor mounts. */
  labels?: EditorLabels
  /** The stored sizes by media id: each box has its shape before its picture comes. */
  mediaSizes?: Record<string, MediaSize>
  /** Without it, media nodes use shades of the text colour and square corners. */
  mediaTheme?: MediaTheme
  /** Applied live: a switch of skin or of text size restyles the open entry. */
  editorTheme: EditorTheme
  /**
   * Any change drops the pictures at once and asks `loadMedia` again: what
   * native may show has changed (a reveal or a re-lock).
   */
  mediaEpoch?: number
  readOnly: boolean
  ref?: Ref<EntryEditorHandle>
  dom?: DOMProps
}

type Mode = 'editable' | 'read-only' | 'unsafe'

/** Keeps the caret's line above the 16 px fade over the attachment strip. */
const CARET_MARGIN = 20
/** The fade over the first 12 px (the entry screen's `fade`), and where a line under it stops. */
const TOP_FADE = 12
const TOP_MARGIN = TOP_FADE + 5

/** The whole WebView is the writing surface: a tap anywhere below the text focuses it. */
const EDITOR_PROPS = {
  attributes: { style: 'min-height: 80vh; outline: none' },
  scrollThreshold: { top: TOP_FADE, right: 0, bottom: CARET_MARGIN, left: 0 },
  scrollMargin: { top: TOP_MARGIN, right: 5, bottom: CARET_MARGIN, left: 5 },
}

/** On the editable element, never in the document. Read-only text stays plain text to VoiceOver. */
function namedEditorProps(name: string | undefined) {
  if (!name) return EDITOR_PROPS
  return { ...EDITOR_PROPS, attributes: { ...EDITOR_PROPS.attributes, 'aria-label': name } }
}

/**
 * The entry editor in a WebView. The Y.Doc lives here; only the full state
 * crosses to native. Safety contract 4: opening never mutates the document,
 * and a document that cannot be loaded safely (schema differs from desktop,
 * bytes do not decode) is shown read-only WITHOUT binding Collaboration,
 * because the binding itself deletes nodes the schema lacks.
 */
export default function EntryEditorDom({
  initialStateB64,
  onUpdate,
  onFlushed,
  onReady,
  onFormatState,
  onLinkPress,
  onRestored,
  onActivity,
  onTop,
  loadMedia,
  openMedia,
  mediaLabels,
  labels,
  mediaSizes,
  mediaTheme,
  editorTheme,
  mediaEpoch,
  readOnly,
  ref,
}: Props) {
  const mountRef = useRef<HTMLDivElement>(null)
  const onUpdateRef = useRef(onUpdate)
  onUpdateRef.current = onUpdate
  const onFlushedRef = useRef(onFlushed)
  onFlushedRef.current = onFlushed
  const onReadyRef = useRef(onReady)
  onReadyRef.current = onReady
  const onFormatStateRef = useRef(onFormatState)
  onFormatStateRef.current = onFormatState
  const onLinkPressRef = useRef(onLinkPress)
  onLinkPressRef.current = onLinkPress
  const onRestoredRef = useRef(onRestored)
  onRestoredRef.current = onRestored
  const onActivityRef = useRef(onActivity)
  onActivityRef.current = onActivity
  const onTopRef = useRef(onTop)
  onTopRef.current = onTop
  const mediaSizesRef = useRef(mediaSizes)
  mediaSizesRef.current = mediaSizes
  /** Saves now what the debounce would save later; a no-op when read-only. */
  const flushRef = useRef<() => Promise<void>>(() => Promise.resolve())
  /** Runs a toolbar command; a no-op until the editable editor exists. */
  const execRef = useRef<(cmd: EditorCommand, arg: string) => void>(() => {})
  const [mode, setMode] = useState<Mode | null>(null)

  // Expo's DOM root never unmounts: when native removes this component (Back,
  // another entry) the page is just torn down and no React cleanup runs. So
  // the screen calls `flush()` and waits for `onFlushed` before leaving.
  useDOMImperativeHandle<BridgeHandle>(
    ref ?? null,
    () => ({
      flush: () => {
        void flushRef.current().finally(() => void onFlushedRef.current())
      },
      exec: (cmd, arg) => {
        if (isEditorCommand(cmd)) execRef.current(cmd, typeof arg === 'string' ? arg : '')
      },
    }),
    [],
  )

  // Links are tappable in every mode, the read-only fallback included.
  useEffect(() => {
    setLinkHandler((url) => void onLinkPressRef.current(url))
    return () => setLinkHandler(null)
  }, [])

  // The same for media nodes.
  useEffect(() => installMediaTaps(), [])

  // Not on mount: the nodes load by themselves then.
  const shownEpoch = useRef(mediaEpoch)
  useLayoutEffect(() => {
    if (shownEpoch.current === mediaEpoch) return
    shownEpoch.current = mediaEpoch
    resetMedia()
  }, [mediaEpoch])

  // Mounted once per entry: the screen keys this component by entry id.
  useEffect(() => {
    const element = mountRef.current
    if (!element) return
    timing?.mark('web.mounted')
    // Starts now, so it runs while the editor is built.
    const fonts = editorTheme.fontEmbedded
      ? fontsLoaded(editorTheme.fontFamily)
      : Promise.resolve()
    // Tiptap emits `create` from a timer after it builds the view, and y-tiptap
    // renders the document synchronously while the view is built: so this runs
    // once, with the text in the DOM (never if the editor is destroyed first).
    // Not `requestAnimationFrame`: WebKit stalls it ~10 s in an empty entry.
    const onCreate = (editable: boolean) => () => {
      timing?.mark('web.editorCreated')
      void fonts.then(() =>
        timing
          ? onReadyRef.current(editable, pageMarks(timing))
          : onReadyRef.current(editable),
      )
    }
    if (timing) void fonts.then(() => timing.mark('web.fontsLoaded'))
    // No refs: a native action is a proxy that finds the current prop by name.
    const media: MediaHost = {
      loadMedia,
      openMedia,
      labels: mediaLabels,
      sizeOf: (mediaId) => mediaSizesRef.current?.[mediaId],
    }
    const doc = new Y.Doc()
    let safe = schemaDifferences(desktopSchemaSnapshot(), mobileSchemaSnapshot()).length === 0
    timing?.mark('web.schemaChecked')
    try {
      if (initialStateB64) Y.applyUpdate(doc, fromBase64(initialStateB64))
    } catch {
      safe = false
    }
    timing?.mark('web.docDecoded')

    if (!safe) {
      setMode('unsafe')
      const editor = new Editor({
        element,
        editable: false,
        editorProps: EDITOR_PROPS,
        extensions: buildMobileExtensions(media),
        content: readOnlyContent(doc),
        onCreate: onCreate(false),
      })
      return () => {
        editor.destroy()
        doc.destroy()
      }
    }

    setMode(readOnly ? 'read-only' : 'editable')
    const editor = new Editor({
      element,
      editable: !readOnly,
      editorProps: readOnly ? EDITOR_PROPS : namedEditorProps(labels?.body),
      extensions: [
        ...buildMobileExtensions(media),
        ...(readOnly ? [] : [EditorBehaviour]),
        Collaboration.configure({ document: doc, field: 'default' }),
      ],
      onCreate: onCreate(!readOnly),
    })
    if (timing) {
      // The document is in the DOM now. Nothing waits for the frame (WebKit can stall it, see
      // `onCreate`): when it comes after `onReady` was sent, it is not in the table.
      timing.mark('web.docInDom')
      requestAnimationFrame(() => timing.mark('web.frame'))
    }
    if (readOnly) {
      return () => {
        editor.destroy()
        doc.destroy()
      }
    }

    // The hint's class (editorCss.ts): on our own element, as ProseMirror sets the attributes of
    // its own. Now, so that the hint is there before the placeholder goes.
    const markEmpty = () => element.classList.toggle('is-empty', editor.isEmpty)
    markEmpty()
    editor.on('transaction', ({ transaction }) => {
      if (transaction.docChanged) markEmpty()
    })

    // Like the desktop's skip of the initial Collaboration sync: save only
    // when the document really differs from what was last stored.
    let lastSaved = Y.snapshot(doc)
    let timer: ReturnType<typeof setTimeout> | null = null
    let inFlight: Promise<void> = Promise.resolve()
    // True while a save is on its way to native (lastSaved already moved on).
    let saving = false
    const save = () => {
      if (timer) clearTimeout(timer)
      timer = null
      const current = Y.snapshot(doc)
      if (Y.equalSnapshots(lastSaved, current)) return
      lastSaved = current
      saving = true
      const contentText = extractPlainText(doc)
      inFlight = onUpdateRef
        .current(
          toBase64(Y.encodeStateAsUpdate(doc)),
          contentText,
          contentText.slice(0, PREVIEW_LENGTH),
        )
        .catch(() => {
          // Retry on the next edit or flush: the stored doc is unchanged.
          lastSaved = Y.snapshot(new Y.Doc())
        })
        .finally(() => {
          saving = false
        })
    }
    /** Dictated texts that wait for the end of an IME composition. */
    const held: string[] = []
    const insertHeld = () => {
      if (editor.isDestroyed) return
      for (const text of held.splice(0)) insertTextCommand(editor, text)
    }
    const insertHeldUnlessComposing = () => {
      if (!editor.isDestroyed && !editor.view.composing) insertHeld()
    }
    // ProseMirror still reads the composed text when the event arrives.
    const onCompositionEnd = () => void setTimeout(insertHeldUnlessComposing)
    flushRef.current = async () => {
      await inFlight
      insertHeld()
      save()
      await inFlight
    }
    // Leading-edge throttle for `onActivity`.
    let lastActivity = 0
    const onDocUpdate = () => {
      if (timer) clearTimeout(timer)
      timer = setTimeout(save, SAVE_DEBOUNCE_MS)
      const now = Date.now()
      if (now - lastActivity >= ACTIVITY_THROTTLE_MS) {
        lastActivity = now
        void onActivityRef.current?.()
      }
    }
    // Backgrounding the app: start the save now. It cannot be awaited, so
    // a kill right after may still lose it.
    const onHidden = () => {
      if (document.visibilityState === 'hidden') save()
    }
    const top = watchTop(editor, (atTop) => void onTopRef.current?.(atTop))
    // A tap on a line half under the top fade puts the caret there and scrolls nothing.
    const clearTopFade = () => {
      if (!editor.view.hasFocus() || !editor.state.selection.empty || top.touching()) return
      const caret = editor.view.coordsAtPos(editor.state.selection.head)
      if (caret.bottom > 0 && caret.top < TOP_FADE) window.scrollBy(0, caret.top - TOP_MARGIN)
    }
    // Typing scrolls by itself (`scrollThreshold`).
    const onSelection = ({ transaction }: EditorEvents['selectionUpdate']) => {
      if (!transaction.docChanged) clearTopFade()
    }
    // The keyboard shortens the page, and WebKit brings the caret back only to
    // its very edge, under the fade. Not `commands.scrollIntoView()`: no
    // transaction while a key may be on its way in.
    const onResize = () => {
      // The title rows that open at the top shorten the page too: the caret must not take it away.
      if (!editor.isFocused || top.atTop()) return
      const caret = editor.view.coordsAtPos(editor.state.selection.head)
      window.scrollBy(0, Math.max(0, caret.bottom + CARET_MARGIN - window.innerHeight))
      clearTopFade()
    }
    doc.on('update', onDocUpdate)
    document.addEventListener('visibilitychange', onHidden)
    window.addEventListener('pagehide', save)
    window.addEventListener('resize', onResize)
    editor.on('selectionUpdate', onSelection)
    editor.view.dom.addEventListener('compositionend', onCompositionEnd)

    // Trailing throttle; an unchanged state does not cross the bridge again.
    let formatTimer: ReturnType<typeof setTimeout> | null = null
    let lastFormat = ''
    const sendFormatState = () => {
      formatTimer = null
      if (editor.isDestroyed) return
      const state = formatState(editor)
      const json = JSON.stringify(state)
      if (json === lastFormat) return
      lastFormat = json
      void onFormatStateRef.current(state)
    }
    const onFormatChange = () => {
      formatTimer ??= setTimeout(sendFormatState, FORMAT_STATE_THROTTLE_MS)
    }
    editor.on('transaction', onFormatChange)
    editor.on('focus', onFormatChange)
    editor.on('blur', onFormatChange)
    execRef.current = (cmd, arg) => {
      if (editor.isDestroyed) return
      if (cmd === 'restoreVersion') {
        // Refuse while anything is unsaved (typed after native's flush, a save
        // still on its way, or a failed save): the pre-restore snapshot holds
        // only the stored doc, so replacing unsaved text would leave it in no
        // version.
        const unsaved = saving || !Y.equalSnapshots(lastSaved, Y.snapshot(doc))
        void onRestoredRef.current(!unsaved && restoreVersionCommand(editor, arg))
      } else if (cmd === 'insertText') {
        held.push(arg)
        insertHeldUnlessComposing()
      } else COMMANDS[cmd](editor, arg)
    }

    return () => {
      // Only runs on an in-page unmount, never on native teardown (see flush).
      doc.off('update', onDocUpdate)
      document.removeEventListener('visibilitychange', onHidden)
      window.removeEventListener('pagehide', save)
      window.removeEventListener('resize', onResize)
      editor.view.dom.removeEventListener('compositionend', onCompositionEnd)
      top.stop()
      if (formatTimer) clearTimeout(formatTimer)
      execRef.current = () => {}
      flushRef.current = () => Promise.resolve()
      save()
      editor.destroy()
      doc.destroy()
    }
    // One document per mount: later prop changes are ignored on purpose.
  }, [])

  return (
    // Expo's DOM root (`#root`) is a row flexbox, which shrinks this wrapper
    // to its content: an empty entry's editor was 0 px wide, so a tap could
    // never land on it. `flex: 1` makes the writing surface the full width.
    <div
      className="memlore-editor"
      style={{
        ...editorVariables(editorTheme),
        ...hintVariable(labels?.hint),
        ...(mediaTheme && mediaVariables(mediaTheme)),
      }}
    >
      <style>
        {/* Below a short text too, where an opaque WebView shows the system's grey in dark. */}
        {`body { background-color: ${editorTheme.page} }` +
          (editorTheme.fontEmbedded ? fontFaceCss(editorTheme.fontFamily) : '') +
          EDITOR_CSS +
          MEDIA_CSS}
      </style>
      {mode === 'unsafe' ? (
        <p data-testid="editor-read-only-fallback">
          {labels?.readOnly ?? 'This entry opens read-only on mobile.'}
        </p>
      ) : null}
      <div ref={mountRef} data-mode={mode ?? 'loading'} />
    </div>
  )
}

/** The variables `EDITOR_CSS` paints with. */
function editorVariables(theme: EditorTheme): CSSProperties {
  // In quotes, a CSS name such as `-apple-system` would be a family of that name.
  const family = (name: string) => (theme.fontEmbedded ? JSON.stringify(name) : name)
  const variables: Record<`--editor-${string}`, string> = {
    '--editor-font': family(theme.fontFamily),
    '--editor-heading-font': family(theme.headingFontFamily),
    '--editor-font-size': `${theme.fontSize}px`,
    '--editor-text': theme.text,
    '--editor-muted': theme.muted,
    '--editor-page': theme.page,
    '--editor-link': theme.link,
    '--editor-selection': theme.selection,
    '--editor-accent': theme.accent,
    '--editor-tick': theme.tick,
    '--editor-highlight': theme.highlight,
    '--editor-quote-bar': theme.quoteBar,
    '--editor-quote-text': theme.quoteText,
    '--editor-code': theme.code,
    '--editor-rule': theme.rule,
    '--editor-radius': `${theme.radius}px`,
  }
  return variables
}

/** The hint as a CSS string; without it, `EDITOR_CSS` draws none. */
function hintVariable(hint: string | undefined): CSSProperties {
  const variable: Record<`--editor-${string}`, string> = hint
    ? { '--editor-hint': JSON.stringify(hint) }
    : {}
  return variable
}

/** The variables `MEDIA_CSS` paints with. */
function mediaVariables(theme: MediaTheme): CSSProperties {
  const variables: Record<`--media-${string}`, string> = {
    '--media-surface': theme.surface,
    '--media-text': theme.text,
    '--media-badge': theme.badge,
    '--media-badge-icon': theme.badgeIcon,
    '--media-radius': `${theme.radius}px`,
  }
  return variables
}

function formatState(editor: Editor): FormatState {
  const href: unknown = editor.getAttributes('link').href
  return {
    active: {
      bold: editor.isActive('bold'),
      italic: editor.isActive('italic'),
      strike: editor.isActive('strike'),
      highlight: editor.isActive('highlight'),
      heading: editor.isActive('heading', { level: 2 }),
      bulletList: editor.isActive('bulletList'),
      orderedList: editor.isActive('orderedList'),
      taskList: editor.isActive('taskList'),
      blockquote: editor.isActive('blockquote'),
      link: editor.isActive('link'),
    },
    focused: editor.isFocused,
    linkHref: typeof href === 'string' && href !== '' ? href : null,
  }
}

/** The toolbar's commands, run as the desktop bubble menu runs them. */
const COMMANDS: Record<EditorCommand, (editor: Editor, arg: string) => void> = {
  bold: (editor) => editor.chain().focus().toggleBold().run(),
  italic: (editor) => editor.chain().focus().toggleItalic().run(),
  strike: (editor) => editor.chain().focus().toggleStrike().run(),
  highlight: (editor) => editor.chain().focus().toggleHighlight().run(),
  heading: (editor) => editor.chain().focus().toggleHeading({ level: 2 }).run(),
  bulletList: (editor) => editor.chain().focus().toggleBulletList().run(),
  orderedList: (editor) => editor.chain().focus().toggleOrderedList().run(),
  taskList: (editor) => editor.chain().focus().toggleTaskList().run(),
  blockquote: (editor) => editor.chain().focus().toggleBlockquote().run(),
  setLink: (editor, arg) => {
    const url = arg.trim()
    const chain = editor.chain().focus().extendMarkRange('link')
    // `unsetLink`, not desktop's `setLink({ href: '' })`, which keeps an empty link mark.
    if (url === '') chain.unsetLink().run()
    // Only a URL a tap can open (desktop's rule without `tel:`); anything else is ignored.
    else {
      const href = safeExternalUrl(url)
      if (href) chain.setLink({ href }).run()
    }
  },
  // Tiptap's `focus` and `blur` finish in a `requestAnimationFrame`, which
  // WebKit stalls ~10 s in an empty entry: that part runs here, synchronously.
  focusEnd: (editor) => {
    editor.commands.focus('end')
    editor.view.focus()
  },
  // Not `commands.blur()`: it also clears the selection, which Done keeps.
  blur: (editor) => editor.view.dom.blur(),
  setContent: setContentCommand,
  restoreVersion: restoreVersionCommand,
  insertMedia: insertMediaCommand,
  insertText: insertTextCommand,
}

/** Native may send anything across the bridge; unknown commands do nothing. */
function isEditorCommand(cmd: unknown): cmd is EditorCommand {
  return typeof cmd === 'string' && Object.hasOwn(COMMANDS, cmd)
}

/**
 * The page's marks for native, sent with `onReady`. What came before this file ran is the
 * page's own record: when it started to load, when the HTML was read (the script loads and runs
 * from there), and when the script had run.
 */
function pageMarks(timing: OpenTiming): OpenMarks {
  timing.mark('web.readySent')
  const marks: OpenMarks = { ...timing.marks, 'web.pageStart': performance.timeOrigin }
  const page = performance.getEntriesByType('navigation')[0] as
    | PerformanceNavigationTiming
    | undefined
  const script = performance
    .getEntriesByType('resource')
    .find((entry) => entry.name.endsWith('.js')) as PerformanceResourceTiming | undefined
  const since: [string, number | undefined][] = [
    ['web.htmlRead', page?.domInteractive],
    // WebKit may not list a script it read from a file.
    ['web.scriptLoaded', script?.responseEnd],
    ['web.scriptRan', page?.domContentLoadedEventStart],
  ]
  // 0 or absent: not recorded.
  for (const [name, at] of since) if (at) marks[name] = performance.timeOrigin + at
  return marks
}

let desktopSnapshotCache: unknown
function desktopSchemaSnapshot(): unknown {
  desktopSnapshotCache ??= desktopSchema.schema
  return desktopSnapshotCache
}

function mobileSchemaSnapshot(): unknown {
  return snapshotSchema(getSchema(buildMobileExtensions()))
}

/** Best-effort content for the read-only fallback, from a copy of the doc. */
function readOnlyContent(doc: Y.Doc): JSONContent | undefined {
  try {
    const copy = new Y.Doc()
    Y.applyUpdate(copy, Y.encodeStateAsUpdate(doc))
    return yDocToProsemirrorJSON(copy, 'default') as JSONContent
  } catch {
    return undefined
  }
}

// --- Desktop `extractPlainText` (src/lib/yjs.ts), copied verbatim ---------
// Including its quirk: the tag is lowercased before the camelCase set is
// checked, so only paragraph/heading/blockquote end with a newline. The Rust
// merge (`yjs_doc::extract_entry_text`) mirrors the same quirk.

function extractPlainText(doc: Y.Doc): string {
  const fragment = doc.getXmlFragment('default')
  return xmlFragmentToText(fragment).trim()
}

function xmlFragmentToText(fragment: Y.XmlFragment): string {
  let result = ''
  for (let i = 0; i < fragment.length; i++) {
    const child = fragment.get(i)
    if (child instanceof Y.XmlText) {
      result += child.toString()
    } else if (child instanceof Y.XmlElement) {
      result += xmlElementToText(child)
    }
  }
  return result
}

const BLOCK_TAGS = new Set([
  'paragraph',
  'heading',
  'listItem',
  'taskItem',
  'blockquote',
  'codeBlock',
  'bulletList',
  'orderedList',
  'taskList',
  'tableRow',
  'tableCell',
  'tableHeader',
  'horizontalRule',
])

function xmlElementToText(elem: Y.XmlElement): string {
  if (elem.nodeName?.toLowerCase() === 'mention') {
    return elem.getAttribute('label') ?? ''
  }
  let result = ''
  for (let i = 0; i < elem.length; i++) {
    const child = elem.get(i)
    if (child instanceof Y.XmlText) {
      result += child.toString()
    } else if (child instanceof Y.XmlElement) {
      result += xmlElementToText(child)
    }
  }
  const tag = elem.nodeName?.toLowerCase() ?? ''
  return BLOCK_TAGS.has(tag) ? result + '\n' : result
}

// --- base64 (no Uint8Array.toBase64 on the iOS 17 WebView) ----------------

function toBase64(bytes: Uint8Array): string {
  let binary = ''
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000))
  }
  return btoa(binary)
}
