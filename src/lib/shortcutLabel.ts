import { osTraits } from './platform'

const MAC_MODIFIERS: Record<string, string> = { mod: '⌘', shift: '⇧', alt: '⌥', ctrl: '⌃' }
const PC_MODIFIERS: Record<string, string> = {
  mod: 'Ctrl',
  shift: 'Shift',
  alt: 'Alt',
  ctrl: 'Ctrl',
}

/** Renders a shortcut spec such as `'mod+shift+L'`: `⌘⇧L` where `osTraits.modKey` is
 * `'meta'`, else `Ctrl+Shift+L`. */
export function formatShortcut(spec: string): string {
  const parts = spec.split('+')
  const key = parts.pop() ?? ''
  if (osTraits.modKey === 'meta') {
    return parts.map((m) => MAC_MODIFIERS[m] ?? m).join('') + key
  }
  return [...parts.map((m) => PC_MODIFIERS[m] ?? m), key].join('+')
}
