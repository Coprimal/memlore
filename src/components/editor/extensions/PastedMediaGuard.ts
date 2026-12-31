import { Extension } from '@tiptap/core'
import type { Node as PmNode } from '@tiptap/pm/model'
import { Plugin, type Transaction } from '@tiptap/pm/state'
import { ySyncPluginKey } from '@tiptap/y-tiptap'

const MEDIA_NODES = ['image', 'video', 'audio']

export interface PastedMediaGuardOptions {
  /**
   * `lost`: media was taken out, only a temporary address of it was there.
   * `linked`: a picture that stays on the web was added.
   */
  onFound: (kind: 'lost' | 'linked') => void
}

/**
 * Media the entry does not own: no stored file behind it, only an address.
 * `lost` when that address is gone after a restart (`blob:`, `file:`, `cid:`,
 * `webkit-fake-url:`, none at all).
 */
function foreignMedia(node: PmNode): 'lost' | 'linked' | null {
  if (!MEDIA_NODES.includes(node.type.name) || node.attrs['data-media-id']) return null
  // A placeholder for media that is known to be gone.
  if (node.attrs['data-media-missing']) return null
  const src = String(node.attrs.src ?? '')
  // The app's own files, as old entries refer to them, or the bytes themselves.
  if (/^(asset:|data:|https?:\/\/asset\.localhost\/)/i.test(src)) return null
  return /^https?:/i.test(src) ? 'linked' : 'lost'
}

/**
 * Whether the change comes from the stored document, another device or undo
 * (`ySync`), or from `setContent` (a restored version). What a plugin appends to
 * such a change, as autolink does, belongs to it.
 */
function isLoaded(tr: Transaction): boolean {
  const root = (tr.getMeta('appendedTransaction') as Transaction | undefined) ?? tr
  return Boolean(root.getMeta(ySyncPluginKey)) || root.getMeta('preventUpdate') !== undefined
}

function foreignSources(doc: PmNode): unknown[] {
  const sources: unknown[] = []
  doc.descendants((node) => {
    if (foreignMedia(node)) sources.push(node.attrs.src)
  })
  return sources
}

/**
 * Keeps media whose address dies with the session out of the entry, however it
 * got in. Only what a change of the user adds: media that the entry has or had
 * while it was open is never touched, so it can be cut and pasted back.
 */
// TODO(later): store the picture of a `blob:` address instead of leaving it out,
// see docs/LATER.md
export const PastedMediaGuard = Extension.create<PastedMediaGuardOptions>({
  name: 'pastedMediaGuard',

  addOptions() {
    return { onFound: () => {} }
  },

  addProseMirrorPlugins() {
    const { onFound } = this.options
    const known = new Set<unknown>()
    return [
      new Plugin({
        appendTransaction(transactions, oldState, newState) {
          if (!transactions.some((tr) => tr.docChanged)) return null
          const loaded = transactions.some(isLoaded)
          for (const src of foreignSources(loaded ? newState.doc : oldState.doc)) known.add(src)
          if (loaded) return null

          const found: { node: PmNode; pos: number; kind: 'lost' | 'linked' }[] = []
          newState.doc.descendants((node, pos) => {
            const kind = foreignMedia(node)
            if (kind) found.push({ node, pos, kind })
          })
          const added = found.filter(({ node }) => !known.has(node.attrs.src))
          const lost = added.filter(({ kind }) => kind === 'lost')
          if (added.length > 0) queueMicrotask(() => onFound(lost.length > 0 ? 'lost' : 'linked'))
          if (lost.length === 0) return null

          const tr = newState.tr
          for (const { node, pos } of lost.reverse()) {
            const $pos = tr.doc.resolve(pos)
            const canGo = $pos.parent.canReplace($pos.index(), $pos.index() + 1)
            const empty = newState.schema.nodes.paragraph.create()
            if (canGo) tr.delete(pos, pos + node.nodeSize)
            else tr.replaceWith(pos, pos + node.nodeSize, empty)
          }
          return tr
        },
      }),
    ]
  },
})
