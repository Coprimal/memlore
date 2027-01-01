import type { SFSymbol } from 'expo-symbols';

/** The hues of `theme.material.discs`. */
export const DISC_HUES = [
  'ochre',
  'violet',
  'teal',
  'green',
  'rose',
  'pink',
  'blue',
  'accent',
  'danger',
  'success',
  'warning',
] as const;

export type DiscHue = (typeof DISC_HUES)[number];

/**
 * One hue per meaning, wherever its symbol shows in a disc (`ui/Disc.tsx`).
 * A symbol that is not here is in the accent.
 */
const HUES: Partial<Record<SFSymbol, DiscHue>> = {
  // The app's look.
  'paintpalette.fill': 'pink',
  // Security: this phone's lock, the second one, the invisible one. Not violet (user, 2026-12-31):
  // that hue is left for a journal's own colour.
  faceid: 'blue',
  touchid: 'blue',
  lock: 'blue',
  'lock.fill': 'blue',
  'lock.shield': 'rose',
  'lock.shield.fill': 'rose',
  'lock.open': 'rose',
  eye: 'teal',
  'eye.slash': 'teal',
  'eye.slash.fill': 'teal',
  // Sync.
  icloud: 'blue',
  'icloud.fill': 'blue',
  'arrow.triangle.2.circlepath': 'green',
  'externaldrive.badge.icloud': 'blue',
  // The library.
  'books.vertical': 'ochre',
  'books.vertical.fill': 'ochre',
  'book.closed': 'ochre',
  'book.closed.fill': 'ochre',
  tag: 'green',
  'tag.fill': 'green',
  'doc.text': 'rose',
  'doc.text.fill': 'rose',
  doc: 'rose',
  // The built-in templates that belong to a time of day.
  'sun.max.fill': 'ochre',
  'cup.and.saucer.fill': 'teal',
  'clock.arrow.circlepath': 'teal',
  // What was deleted, and what deletes.
  trash: 'warning',
  'trash.fill': 'warning',
  'exclamationmark.triangle': 'danger',
  'exclamationmark.triangle.fill': 'danger',
};

export function discHue(symbol: SFSymbol): DiscHue {
  return HUES[symbol] ?? 'accent';
}
