import type { EntryRow } from '@/modules/memlore-core';
import { dropThumbs, forgetThumb } from './thumbCache';

// Every row a list or an entry read has seen, by id: the entry screen shows its
// title and preview at once from here, before `getEntry` answers. Cleared and
// closed while the vault is locked (useVault), so no row outlives the lock and
// a read that answers after the lock cannot put one back.
const rows = new Map<string, EntryRow>();
let open = false;

export function getCachedRow(id: string): EntryRow | undefined {
  return rows.get(id);
}

/**
 * A locked or invisible row is never cached: its title and preview were read
 * only because the second lock was revealed or its vault was open, and must
 * not outlive either. Such a row also drops an older plain copy of the entry.
 */
export function putCachedRow(row: EntryRow): void {
  if (row.isLocked || row.isInvisible) {
    rows.delete(row.id);
    return;
  }
  if (open) rows.set(row.id, row);
}

export function removeCachedRow(id: string): void {
  rows.delete(id);
  forgetThumb(id);
}

/**
 * A sync changed entries: every row may be stale. The pictures stay for the rows
 * that the lists keep on screen; the lists' next read forgets those of rows that
 * left or are covered now.
 */
export function dropCachedTexts(): void {
  rows.clear();
}

/**
 * A second-lock reveal or an invisible vault ended: drop every row and
 * thumbnail (which can be a locked or invisible entry's), but keep taking plain
 * rows while the vault stays unlocked. Never reopens the cache, so it is safe
 * when the vault locked in the same tick.
 */
export function dropCachedRows(): void {
  rows.clear();
  dropThumbs();
}

/** The vault locked: drop every row and thumbnail and take no new ones. */
export function clearRowCache(): void {
  open = false;
  dropCachedRows();
}

/** The vault unlocked: rows can be cached again. */
export function enableRowCache(): void {
  open = true;
}
