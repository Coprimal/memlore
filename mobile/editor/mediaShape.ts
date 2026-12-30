/** A box's width / height, kept sane: the numbers come from another device. */
const MIN_RATIO = 0.25
const MAX_RATIO = 8

/** null when the size is not usable. */
export function ratioOf(width: unknown, height: unknown): number | null {
  const [w, h] = [Number(width), Number(height)]
  if (!(w > 0 && h > 0 && Number.isFinite(w / h))) return null
  return Math.min(MAX_RATIO, Math.max(MIN_RATIO, w / h))
}

/**
 * The shape of a picture's box before the picture is there, the same in the
 * editor (mediaNodeView.ts) and in its native stand-in (EntryPlaceholder).
 */
export function mediaRatio(node: string, width: unknown, height: unknown): number {
  return ratioOf(width, height) ?? (node === 'video' ? 16 / 9 : 4 / 3)
}
