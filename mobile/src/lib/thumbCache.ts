/** The picture a list row shows for its entry. */
export interface EntryThumb {
  mediaId: string;
  /** A `data:image/jpeg` URL: the picture is never written to disk. */
  dataUrl: string;
  isVideo: boolean;
}

// The Entries list's thumbnails by entry id, in memory only. A picture can be
// a locked or invisible entry's, read while it was revealed or its vault open,
// so everything that drops the row cache drops these too (rowCache.ts), and so
// does every change of the list's view (useEntryThumbs).
const thumbs = new Map<string, EntryThumb>();
// The lines of a row's preview at the row's full width, with the text they were
// counted for: the preview keeps them when a picture narrows it.
const previewLines = new Map<string, { text: string; lines: number }>();
const listeners = new Map<string, Set<() => void>>();
let epoch = 0;

function notify(entryId: string): void {
  for (const listener of [...(listeners.get(entryId) ?? [])]) listener();
}

/** Changes with every `dropThumbs`: a picture asked for before it is not kept. */
export function thumbEpoch(): number {
  return epoch;
}

export function getThumb(entryId: string): EntryThumb | null {
  return thumbs.get(entryId) ?? null;
}

/** null: the entry has no picture any more. */
export function setThumb(entryId: string, thumb: EntryThumb | null): void {
  if (thumb) thumbs.set(entryId, thumb);
  else if (!thumbs.delete(entryId)) return;
  notify(entryId);
}

export function dropThumbs(): void {
  epoch += 1;
  const dropped = [...thumbs.keys()];
  thumbs.clear();
  previewLines.clear();
  for (const entryId of dropped) notify(entryId);
}

export function notePreviewLines(entryId: string, text: string, lines: number): void {
  previewLines.set(entryId, { text, lines });
}

/** null when that text was never laid out at the row's full width. */
export function notedPreviewLines(entryId: string, text: string): number | null {
  const noted = previewLines.get(entryId);
  return noted?.text === text ? noted.lines : null;
}

export function subscribeThumb(entryId: string, listener: () => void): () => void {
  const own = listeners.get(entryId) ?? new Set();
  listeners.set(entryId, own.add(listener));
  return () => {
    own.delete(listener);
    if (own.size === 0 && listeners.get(entryId) === own) listeners.delete(entryId);
  };
}
