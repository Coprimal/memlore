/**
 * The entry's look: every node and mark of the mobile schema (extensions.ts),
 * with the desktop editor's proportions (`.ProseMirror` in src/styles/globals.css).
 * Fonts, the text size, colours and the radius are the `--editor-*` variables `EntryEditorDom`
 * sets from the theme. The WebView has no CSS reset, so the browser's margins
 * go first. EntryPlaceholder repeats the padding, the text's size and 1.5 lines and
 * the 1em between paragraphs: change both together. The bottom padding lets the last
 * line scroll clear of the fade above the attachment strip.
 * A heading grows with the phone's text size up to 58 px, the ceiling of the native titles
 * (`typeCap`), and is never smaller than the body.
 * `is-empty` is on the element around `.ProseMirror` while an editable document has nothing in it.
 */
export const EDITOR_CSS = `
/* What the browser draws itself is dark too, whatever the phone's appearance. */
:root { color-scheme: dark }
/* The phone's text size is in --editor-font-size: WebKit must not enlarge the text again. */
:root { -webkit-text-size-adjust: 100% }
body { margin: 0 }
.memlore-editor {
  flex: 1; min-width: 0; padding: 12px 20px 28px;
  font: 400 var(--editor-font-size) / 1.5 var(--editor-font), system-ui, sans-serif; font-synthesis: none;
  color: var(--editor-text); background-color: var(--editor-page); caret-color: var(--editor-accent);
}
/* Not TipTap's break-spaces, which wraps a word early when only the space after it does not fit. */
.ProseMirror { white-space: pre-wrap }
.ProseMirror ::selection { background-color: var(--editor-selection) }
.ProseMirror :where(p, h1, h2, h3, h4, h5, h6, ul, ol, blockquote, pre) { margin: 0 }
.ProseMirror > * + * { margin-top: 1em }
/* What to write here: drawn, never in the document. No height, so the caret stays where it is. Only
   in a lone paragraph: a new list or heading is as empty. */
.is-empty .ProseMirror > p:only-child::before {
  content: var(--editor-hint); float: left; height: 0; color: var(--editor-muted); pointer-events: none;
}

.ProseMirror :is(h1, h2, h3, h4, h5, h6) {
  font-family: var(--editor-heading-font), system-ui, sans-serif; font-weight: 700;
}
.ProseMirror h1 { font-size: clamp(1em, 1.5em, 58px); line-height: 1.3; margin-top: 1.4em; margin-bottom: 0.3em }
.ProseMirror h2 { font-size: clamp(1em, 1.25em, 58px); line-height: 1.35; margin-top: 1.2em; margin-bottom: 0.25em }
.ProseMirror h3 { font-size: clamp(1em, 1.1em, 58px); line-height: 1.4; margin-top: 1em; margin-bottom: 0.2em }
.ProseMirror :is(h4, h5, h6) { font-size: 1em; line-height: 1.4; margin-top: 0.8em; margin-bottom: 0.2em }
.ProseMirror > :first-child { margin-top: 0 }

.ProseMirror strong { font-weight: 700 }
.ProseMirror a[href] { color: var(--editor-link); text-decoration: underline; text-underline-offset: 2px }
.ProseMirror mark {
  padding: 0.05em 0; border-radius: 0.125rem; color: inherit; background-color: var(--editor-highlight);
}
.ProseMirror code {
  padding: 0.15em 0.35em; border-radius: 0.25rem;
  font-family: ui-monospace, monospace; font-size: 0.875em; background-color: var(--editor-code);
}
.ProseMirror [data-type='mention'] { color: var(--editor-link) }

.ProseMirror :is(ul, ol) { padding-inline-start: 1.5em }
.ProseMirror li::marker { color: var(--editor-muted) }
.ProseMirror li + li, .ProseMirror li :is(ul, ol) { margin-top: 0.15em }
.ProseMirror ul[data-type='taskList'] { list-style: none; padding-inline-start: 0.25em }
.ProseMirror ul[data-type='taskList'] > li { display: flex; align-items: baseline; gap: 0.5em }
.ProseMirror ul[data-type='taskList'] > li > label { flex-shrink: 0 }
/* Drawn here: the browser's unticked box is black in dark, a hole in the page. */
.ProseMirror ul[data-type='taskList'] input {
  appearance: none; box-sizing: border-box; position: relative; width: 1.1em; height: 1.1em; margin: 0;
  font: inherit; vertical-align: -0.2em; border: 1.5px solid var(--editor-muted); border-radius: 0.3em;
  background-color: var(--editor-code);
}
.ProseMirror ul[data-type='taskList'] input:checked {
  border-color: var(--editor-accent); background-color: var(--editor-accent);
}
.ProseMirror ul[data-type='taskList'] input:checked::before {
  content: ''; position: absolute; inset: 0; width: 0.25em; height: 0.5em; margin: auto;
  border: solid var(--editor-tick); border-width: 0 2px 2px 0; translate: 0 -0.06em; rotate: 45deg;
}
.ProseMirror ul[data-type='taskList'] > li > div { flex: 1; min-width: 0 }
.ProseMirror li[data-checked='true'] > div { color: var(--editor-muted); text-decoration: line-through }

.ProseMirror blockquote {
  padding-inline-start: 1em; border-inline-start: 3px solid var(--editor-quote-bar); color: var(--editor-quote-text);
}
.ProseMirror pre {
  padding: 0.85em 1em; overflow-x: auto; border: 1px solid var(--editor-rule); border-radius: var(--editor-radius);
  font-family: ui-monospace, monospace; font-size: 0.875em; line-height: 1.6; background-color: var(--editor-code);
}
.ProseMirror pre code { padding: 0; border-radius: 0; font-size: 1em; background: none }
.ProseMirror hr { margin: 1.5em 0; border: none; border-top: 1px solid var(--editor-rule) }

.ProseMirror .tableWrapper { overflow-x: auto }
.ProseMirror table { width: 100%; border-collapse: collapse }
.ProseMirror :is(th, td) {
  padding: 0.45em 0.75em; border: 1px solid var(--editor-rule); text-align: start; vertical-align: top;
}
.ProseMirror th { font-weight: 700; background-color: var(--editor-code) }

.ProseMirror [data-type='block-math'] { padding: 0.35em 0; overflow-x: auto; text-align: center }
/* KaTeX's stylesheet is not bundled: only its MathML shows, or the formula would appear twice. */
.ProseMirror .katex-html { display: none }
`
