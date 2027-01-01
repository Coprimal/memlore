import { describe, expect, it } from 'vitest';
import type { MemloreErrorCode } from '@/modules/memlore-core';
import en from '../../../src/locales/en/auth.json';
import vi from '../../../src/locales/vi/auth.json';
import { translate } from '../i18n';
import {
  ERROR_TEXT_CODES,
  IDLE,
  reduceTransfer,
  transferErrorKey,
  transferPercent,
  type TransferEvent,
  type TransferKind,
  type TransferState,
  untoldImport,
} from './transfer';

const after = (...events: TransferEvent[]): TransferState => events.reduce(reduceTransfer, IDLE);

const start = (job = 1, kind: TransferKind = 'export'): TransferEvent => ({
  type: 'start',
  job,
  kind,
});
const progress: TransferEvent = { type: 'progress', phase: 'writing', done: 40, total: 100 };
const stop: TransferEvent = { type: 'stop' };
const reset: TransferEvent = { type: 'reset' };
const exported = (missing = 0, job = 1): TransferEvent => ({
  type: 'exported',
  job,
  token: `file-${job}`,
  result: { bytes: 10, entries: 2, attachments: 3, missing },
});
const imported = (problems: number, cancelled: boolean): TransferEvent => ({
  type: 'imported',
  job: 1,
  result: { imported: 4, skipped: 1, problems, cancelled },
});
const failed = (code: MemloreErrorCode): TransferEvent => ({ type: 'failed', job: 1, code });

describe('late events', () => {
  it('ignores progress after a stop, a lock and every ending', () => {
    const states = [
      after(start(), stop),
      after(start(), progress, stop),
      after(start(), progress, reset),
      after(start(), progress, exported()),
      after(start(1, 'import'), progress, imported(0, false)),
      after(start(), progress, failed('ERR_IO')),
    ];
    for (const state of states) expect(reduceTransfer(state, progress)).toBe(state);
  });

  it('never shows the file of a job that was stopped, locked away or replaced', () => {
    expect(after(start(), progress, stop, exported())).toEqual(IDLE);
    expect(after(start(), reset, exported())).toEqual(IDLE);
    const next = after(start(1), reset, start(2));
    expect(reduceTransfer(next, exported(0, 1))).toBe(next);
  });

  it('refuses a second start without touching the running job or a ready file', () => {
    for (const state of [after(start()), after(start(), progress), after(start(), exported())]) {
      expect(reduceTransfer(state, start(2, 'import'))).toBe(state);
    }
  });
});

it('a lock resets every state', () => {
  const states = [
    after(start()),
    after(start(), progress),
    after(start(), progress, stop),
    after(start(), exported()),
    after(start(1, 'import'), imported(0, false)),
    after(start(), failed('ERR_IO')),
  ];
  for (const state of states) expect(reduceTransfer(state, reset)).toEqual(IDLE);
});

it('keeps the count of an unfinished import that a lock takes from the screen', () => {
  const begun = [start(1, 'import'), progress];
  // iOS ended it in the background, then the auto-lock came; or the lock came first.
  expect(untoldImport(after(...begun, imported(0, true)), reset)).toBe(4);
  expect(untoldImport(after(...begun, reset), imported(0, true))).toBe(4);
  expect(untoldImport(after(...begun, stop, reset), imported(0, true))).toBe(4);
  // Told on the screen, the user's own stop, or nothing left to add.
  expect(untoldImport(after(...begun), imported(0, true))).toBeNull();
  expect(untoldImport(after(...begun, stop, imported(0, true)), reset)).toBeNull();
  expect(untoldImport(after(...begun, imported(0, false)), reset)).toBeNull();
  expect(untoldImport(after(...begun, reset), imported(0, false))).toBeNull();
});

describe('errors', () => {
  it('has a text in both languages for every code and every kind of job', () => {
    for (const kind of ['export', 'import', 'sheet', 'read_sheet'] as const) {
      for (const code of ERROR_TEXT_CODES) {
        const key = transferErrorKey(kind, code);
        for (const [locale, auth] of Object.entries({ en, vi })) {
          // `translate` answers the key itself when the table lacks it.
          expect(translate([{ locale, strings: { auth } }], key), `${locale} ${key}`).not.toBe(key);
        }
      }
    }
  });

  it('says nothing when the picker was closed', () => {
    expect(after(start(1, 'import'), failed('ERR_CANCELLED'))).toEqual(IDLE);
  });
});

describe('results', () => {
  it('an export with missing attachments is never complete and says so', () => {
    expect(after(start(), exported(0))).toMatchObject({ status: 'ready', complete: true });
    expect(after(start(), exported(2))).toMatchObject({
      status: 'ready',
      complete: false,
      texts: [
        { key: 'mobile.transfer.export_ready' },
        { key: 'mobile.transfer.export_incomplete', vars: { count: 2 } },
      ],
    });
  });

  it('an import that was stopped or had problems is never complete and says so', () => {
    const begun = start(1, 'import');
    expect(after(begun, imported(0, false))).toMatchObject({ status: 'done', complete: true });
    expect(after(begun, imported(3, false))).toMatchObject({
      complete: false,
      texts: [
        { key: 'mobile.transfer.import_done' },
        { key: 'mobile.transfer.import_problems', vars: { count: 3 } },
      ],
    });
    // Also after the user's own stop: what it added stays.
    expect(after(begun, progress, stop, imported(0, true))).toMatchObject({
      status: 'done',
      complete: false,
      texts: [{ key: 'mobile.transfer.import_stopped', vars: { count: 4 } }],
    });
  });
});

it('the percent is null without a total and stays within 0 and 100', () => {
  expect(transferPercent(0, 0)).toBeNull();
  expect(transferPercent(5, 0)).toBeNull();
  expect(transferPercent(0, 100)).toBe(0);
  expect(transferPercent(1, 3)).toBe(33);
  expect(transferPercent(120, 100)).toBe(100);
  expect(transferPercent(-1, 100)).toBe(0);
});
