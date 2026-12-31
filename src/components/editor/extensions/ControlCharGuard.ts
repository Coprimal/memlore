import { Extension } from '@tiptap/core'
import { Plugin } from '@tiptap/pm/state'

const TAB_AND_LINE_BREAKS = [9, 10, 13]

/** A key press that would type a control character, such as Escape (27). */
export function isControlChar(charCode: number): boolean {
  return (charCode < 32 && !TAB_AND_LINE_BREAKS.includes(charCode)) || charCode === 127
}

/**
 * Browsers type no control characters, but ProseMirror does: with a selected photo
 * or video it puts the character of any key press in its place. WebKit has one for
 * Escape, so the Escape that closed a dialog replaced the photo behind it.
 */
export const ControlCharGuard = Extension.create({
  name: 'controlCharGuard',

  addProseMirrorPlugins() {
    return [
      new Plugin({ props: { handleKeyPress: (_view, event) => isControlChar(event.charCode) } }),
    ]
  },
})
