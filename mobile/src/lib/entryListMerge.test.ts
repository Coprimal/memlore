import { describe, expect, it } from 'vitest';
import type { EntryPage, EntryRow, Journal } from '@/modules/memlore-core';
import {
  appendRows,
  ENTRY_PAGE_SIZE,
  mergeFirstPage,
  nextEntryPage,
  readGoesOn,
  rowsSince,
  sameJournalLocks,
  storedUnannounced,
} from './entryListMerge';

/** Entry `n`: the greater, the newer. */
function row(n: number, patch: Partial<EntryRow> = {}): EntryRow {
  return {
    id: `e${String(n).padStart(3, '0')}`,
    title: `Entry ${n}`,
    previewText: null,
    entryDate: n * 100,
    emotion: null,
    isFavorite: false,
    journalId: 'j1',
    isLocked: false,
    isInvisible: false,
    ...patch,
  };
}

/** The engine's entries `count` to 1, newest first. */
const entries = (count: number) => Array.from({ length: count }, (_, i) => row(count - i));

/** Page `page` of `all` as the engine answers it: new objects each time. */
function read(all: readonly EntryRow[], page: number): EntryPage {
  const sorted = all
    .slice()
    .sort((a, b) => b.entryDate - a.entryDate || (a.id < b.id ? 1 : -1));
  const end = page * ENTRY_PAGE_SIZE;
  return {
    items: sorted.slice(end - ENTRY_PAGE_SIZE, end).map((item) => ({ ...item })),
    total: all.length,
    hasMore: end < all.length,
  };
}

function load(all: readonly EntryRow[], pages: number) {
  let rows: EntryRow[] = [];
  for (let page = 1; page <= pages; page++) rows = appendRows(rows, read(all, page).items);
  return { rows, total: all.length };
}

const ids = (rows: readonly EntryRow[]) => rows.map((item) => item.id);
const without = (all: readonly EntryRow[], id: string) => all.filter((item) => item.id !== id);

describe('mergeFirstPage', () => {
  it('keeps the array and every row object when nothing changed', () => {
    const all = entries(100);
    const old = load(all, 3);
    const merged = mergeFirstPage(old, read(all, 1), new Map());
    expect(merged.rows).toBe(old.rows);
    expect(merged).toMatchObject({ changed: [], left: [], complete: true });
  });

  it('updates an edited row in place and leaves the others their objects', () => {
    const all = entries(100);
    const old = load(all, 3);
    const edited = row(55, { title: 'New title' });
    const now = [...without(all, edited.id), edited];
    const merged = mergeFirstPage(old, read(now, 1), new Map([[edited.id, edited]]));
    expect(ids(merged.rows)).toEqual(ids(old.rows));
    expect(merged.rows[45]).toBe(edited);
    expect(merged.rows.filter((item, i) => item !== old.rows[i])).toEqual([edited]);
    expect(merged).toMatchObject({ changed: [edited.id], left: [], complete: true });
  });

  it.each([
    ['up into the first page', 55, 9950],
    ['down inside the loaded part', 98, 5050],
    // The same second as another entry: the greater id first.
    ['onto the date of another entry', 98, 6000],
  ])('moves a row whose date changed %s', (_, n, entryDate) => {
    const all = entries(100);
    const old = load(all, 3);
    const moved = row(n, { entryDate });
    const now = [...without(all, moved.id), moved];
    const merged = mergeFirstPage(old, read(now, 1), new Map([[moved.id, moved]]));
    expect(merged.rows).toEqual(load(now, 3).rows);
    expect(merged.complete).toBe(true);
  });

  it('leaves out a row moved past the last loaded one until its page is read', () => {
    const all = entries(100);
    const moved = row(98, { entryDate: 1050 });
    const now = [...without(all, moved.id), moved];
    const merged = mergeFirstPage(load(all, 3), read(now, 1), new Map([[moved.id, moved]]));
    expect(ids(merged.rows)).toEqual(ids(load(now, 3).rows.slice(0, 59)));
    expect(merged).toMatchObject({ left: [moved.id], complete: true });
  });

  it('drops a removed row, and the next pages skip and repeat nothing', () => {
    const all = entries(100);
    const gone = row(70).id;
    const now = without(all, gone);
    const merged = mergeFirstPage(load(all, 3), read(now, 1), new Map([[gone, null]]));
    expect(merged).toMatchObject({ left: [gone], complete: true });
    expect(merged.rows).toHaveLength(59);

    let { rows } = merged;
    while (rows.length < now.length) rows = appendRows(rows, read(now, nextEntryPage(rows)).items);
    expect(ids(rows)).toEqual(ids(now));
  });

  // A touched entry that was not loaded may be new, back from Trash, or only
  // opened from Search: one more entry and no more both agree with it.
  it.each([
    ['new', entries(100), [...entries(100), row(101)], row(101)],
    ['not loaded before', entries(100), entries(100), row(5)],
    ['the first one', [], [row(1)], row(1)],
  ])('takes a touched entry that is %s', (_, all, now, touched) => {
    const merged = mergeFirstPage(load(all, 2), read(now, 1), new Map([[touched.id, touched]]));
    expect(merged.rows).toEqual(load(now, 5).rows.slice(0, merged.rows.length));
    expect(merged.complete).toBe(true);
  });

  it('is not complete when something else changed too', () => {
    const all = entries(100);
    const old = load(all, 3);
    const unseen = without(all, row(50).id);
    expect(mergeFirstPage(old, read(unseen, 1), new Map()).complete).toBe(false);
    // One went and one came: the total alone does not say it.
    expect(mergeFirstPage(old, read([...unseen, row(101)], 1), new Map()).complete).toBe(false);
    // Nor in a list that is wholly loaded.
    const few = entries(30);
    const swapped = [...without(few, row(3).id), row(31)];
    expect(mergeFirstPage(load(few, 2), read(swapped, 1), new Map()).complete).toBe(false);
  });
});

// Fail closed: a row shown after a lock change may be one that is hidden now.
describe('rowsSince', () => {
  it('a lock change blanks the rows, a sync change keeps them', () => {
    const read = { lock: '0:0:', sync: 0 };
    expect(rowsSince(read, { lock: '0:1:', sync: 0 })).toBe('blank');
    expect(rowsSince(read, { lock: '0:0:', sync: 1 })).toBe('reload');
    // Together, in either order, the lock wins.
    expect(rowsSince(read, { lock: '0:1:', sync: 1 })).toBe('blank');
    expect(rowsSince(read, { ...read })).toBe('merge');
  });

  it('a lock change stops a running reload, another sync lets one for a sync end', () => {
    const began = { lock: '0:0:', sync: 1 };
    expect(readGoesOn(began, { lock: '0:0:', sync: 2 }, true)).toBe(true);
    expect(readGoesOn(began, { lock: '0:1:', sync: 2 }, true)).toBe(false);
    // Nothing is on screen yet: what was read before the sync is not put there.
    expect(readGoesOn(began, { lock: '0:0:', sync: 2 }, false)).toBe(false);
  });
});

// Fail closed: native cancels a sync at every background, and a lock set on another
// device may be stored by then, on a page the list would not read again.
describe('storedUnannounced', () => {
  it.each([
    ['cancelled after it stored', 'idle', false, true, true],
    ['failed after it stored', 'error', false, true, true],
    ['cancelled before it stored', 'idle', false, false, false],
    ['synced: it said so itself', 'synced', false, true, false],
    ['still running (a stall retry)', 'syncing', true, true, true],
    ['a sync starting', 'syncing', true, false, false],
    ['failed, still running: the end answers', 'error', true, true, false],
  ] as const)('%s', (_, phase, running, mayHaveStored, signal) => {
    expect(storedUnannounced({ phase, running }, mayHaveStored)).toBe(signal);
  });
});

// Fail closed: a journal locked on another device covers its entries on every
// page, and a list that only reads its first page again would keep the others.
describe('sameJournalLocks', () => {
  const journal = (id: string, patch: Partial<Journal> = {}) =>
    ({ id, name: id, color: null, isLocked: false, isInvisible: false, ...patch }) as Journal;
  const before = [journal('a'), journal('b')];

  it.each([
    ['nothing changed', [journal('a'), journal('b')], true],
    ['a new or renamed journal', [journal('b', { name: 'B' }), journal('a'), journal('c')], true],
    ['a locked one', [journal('a', { isLocked: true }), journal('b')], false],
    ['one made invisible', [journal('a'), journal('b', { isInvisible: true })], false],
    ['one no longer listed', [journal('a')], false],
  ])('%s', (_, now, same) => {
    expect(sameJournalLocks(before, now)).toBe(same);
  });
});
