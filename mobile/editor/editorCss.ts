/**
 * The entry's look: every node and mark of the mobile schema (extensions.ts),
 * with the desktop editor's proportions (`.ProseMirror` in src/styles/globals.css).
 * Fonts, colours and the radius are the `--editor-*` variables `EntryEditorDom`
 * sets from the theme. The WebView has no CSS reset, so the browser's margins
 * go first. EntryPlaceholder repeats the padding, the 17 px / 1.5 text and the
 * 1em between paragraphs: change both together. The bottom padding lets the last
 * line scroll clear of the fade above the attachment strip.
 */
export const EDITOR_CSS = `
/* An unticked checkbox follows light and dark. */
:root { color-scheme: light dark }
body { margin: 0 }
.memlore-editor {
  flex: 1; min-width: 0; padding: 12px 20px 28px;
  font: 400 17px / 1.5 var(--editor-font), system-ui, sans-serif; font-synthesis: none;
  color: var(--editor-text); background-color: var(--editor-page); caret-color: var(--editor-accent);
}
/* Not TipTap's break-spaces, which wraps a word early when only the space after it does not fit. */
.ProseMirror { white-space: pre-wrap }
.ProseMirror ::selection { background-color: var(--editor-selection) }
.ProseMirror :where(p, h1, h2, h3, h4, h5, h6, ul, ol, blockquote, pre) { margin: 0 }
.ProseMirror > * + * { margin-top: 1em }

.ProseMirror :is(h1, h2, h3, h4, h5, h6) {
  font-family: var(--editor-heading-font), system-ui, sans-serif; font-weight: 700;
}
.ProseMirror h1 { font-size: 1.5em; line-height: 1.3; margin-top: 1.4em; margin-bottom: 0.3em }
.ProseMirror h2 { font-size: 1.25em; line-height: 1.35; margin-top: 1.2em; margin-bottom: 0.25em }
.ProseMirror h3 { font-size: 1.1em; line-height: 1.4; margin-top: 1em; margin-bottom: 0.2em }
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
.ProseMirror ul[data-type='taskList'] input { margin: 0; accent-color: var(--editor-accent) }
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
