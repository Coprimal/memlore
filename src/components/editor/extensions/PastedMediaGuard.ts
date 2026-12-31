import { Extension } from '@tiptap/core'
import type { Node as PmNode } from '@tiptap/pm/model'
import { Plugin } from '@tiptap/pm/state'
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
  // The app's own files, as old entries refer to them.
  if (/^(asset:|https?:\/\/asset\.localhost\/)/i.test(src)) return null
  return /^https?:/i.test(src) ? 'linked' : 'lost'
}

/**
 * Keeps media whose address dies with the session out of the entry, however it
 * got in. Only what a change adds: media that was in the entry before is never
 * touched, and neither is a change from the stored document, another device,
 * undo (`ySync`) or `setContent` (a restored version).
 */
export const PastedMediaGuard = Extension.create<PastedMediaGuardOptions>({
  name: 'pastedMediaGuard',

  addOptions() {
    return { onFound: () => {} }
  },

  addProseMirrorPlugins() {
    const { onFound } = this.options
    return [
      new Plugin({
        appendTransaction(transactions, oldState, newState) {
          const local = transactions.some(
            (tr) =>
              tr.docChanged &&
              !tr.getMeta(ySyncPluginKey) &&
              tr.getMeta('preventUpdate') === undefined,
          )
          if (!local) return null

          const found: { node: PmNode; pos: number; kind: 'lost' | 'linked' }[] = []
          newState.doc.descendants((node, pos) => {
            const kind = foreignMedia(node)
            if (kind) found.push({ node, pos, kind })
          })
          if (found.length === 0) return null

          const before = new Set<unknown>()
          oldState.doc.descendants((node) => {
            if (foreignMedia(node)) before.add(node.attrs.src)
          })
          const added = found.filter(({ node }) => !before.has(node.attrs.src))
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
