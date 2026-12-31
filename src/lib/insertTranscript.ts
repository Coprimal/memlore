import type { Editor } from '@tiptap/core'

/** The paragraphs of an edited transcript: every line break starts one. */
export function transcriptParagraphs(text: string): string[] {
  return text
    .split(/\n+/)
    .map((line) => line.trim())
    .filter((line) => line !== '')
}

/**
 * Add a transcript to the end of the entry. A transcript is untrusted text: it
 * goes in as plain text nodes, never as HTML. Focus, caret and scroll stay.
 */
export function insertTranscript(editor: Editor, text: string): void {
  const { schema, doc, tr } = editor.state
  const paragraphs = transcriptParagraphs(text).map((line) =>
    schema.nodes.paragraph.create(null, schema.text(line)),
  )
  if (paragraphs.length === 0) return
  // The empty paragraph that ends an entry stays the last one.
  const last = doc.lastChild
  const trailing = last?.type === schema.nodes.paragraph && last.content.size === 0
  editor.view.dispatch(tr.insert(doc.content.size - (trailing ? last.nodeSize : 0), paragraphs))
}
