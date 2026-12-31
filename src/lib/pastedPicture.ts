import type { Slice } from '@tiptap/pm/model'

/**
 * How to take a paste that may be a picture:
 * - `items`: the event carries it (macOS, Windows, web).
 * - `native`: WebKitGTK hands a page neither pictures nor files, only an empty
 *   event. Let ProseMirror catch what the engine itself pastes, and look again.
 * - `clipboard`: the backend must read the pictures from the clipboard.
 * - `default`: not a picture on its own.
 */
export type PictureSource = 'items' | 'native' | 'clipboard' | 'default'

export interface PasteFacts {
  isLinux: boolean
  /** Picture items in the event. */
  pictureItems: number
  /** As the event gave them: a page can read it only while it is dispatched. */
  types: readonly string[]
  text: string
  html: string
  /** This is the second look, `slice` is what the engine pasted. */
  captured: boolean
  slice: Slice
}

export function pictureSource(paste: PasteFacts): PictureSource {
  if (paste.pictureItems > 0) return 'items'
  if (!paste.isLinux) return 'default'
  if (!paste.captured && !paste.text && !paste.html) return 'native'
  // The engine has nothing for a picture it cannot draw (HEIC), and the paths of
  // copied files as text. A clipboard without a picture gives the slice back.
  if (paste.captured && (paste.slice.size === 0 || paste.types.includes('text/uri-list'))) {
    return 'clipboard'
  }
  return isPictureOnly(paste.slice, paste.html) ? 'clipboard' : 'default'
}

/** A copied picture often comes with an `<img>` of its web address, and no text. */
function isPictureOnly(slice: Slice, html: string): boolean {
  let picture = hasImageTag(html)
  let other = false
  slice.content.descendants((node) => {
    if (node.type.name === 'image') {
      picture = true
      // Copied inside Memlore: the node itself refers to the stored media.
      other ||= Boolean(node.attrs['data-media-id'])
    } else if (node.isText) {
      other ||= Boolean(node.text?.trim())
    } else {
      other ||= node.isLeaf && node.type.name !== 'hardBreak'
    }
    return !other
  })
  return picture && !other
}

const hasImageTag = (html: string): boolean => /<img\b/i.test(html)

/**
 * Whether pasted HTML has a picture that the editor's schema drops without a
 * trace: embedded in the HTML, or without an address (WebKit takes local ones out).
 */
export function dropsPicture(html: string): boolean {
  const tags = html.match(/<img\b(?:"[^"]*"|'[^']*'|[^'">])*>/gi) ?? []
  return tags.some((tag) => !/\ssrc\s*=\s*["']?\s*(?!data:)[^\s"'>]/i.test(tag))
}
