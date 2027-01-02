import { describe, expect, it } from 'vitest';
import type { VoiceMemoEvent, VoiceMemoPhase } from '@/modules/memlore-core';
import { formatClock, type MemoAction, memoReducer, type MemoView, NO_MEMO } from './voiceMemo';

const after = (...actions: MemoAction[]): MemoView => actions.reduce(memoReducer, NO_MEMO);

const event = (phase: VoiceMemoPhase, more: Partial<VoiceMemoEvent> = {}): MemoAction => ({
  type: 'event',
  event: { phase, seconds: 3.4, level: 0.5, position: null, reason: null, ...more },
});
const ended = (reason: VoiceMemoEvent['reason']): MemoAction =>
  event('idle', { seconds: 0, level: 0, reason });
const RECORDING: MemoAction[] = [{ type: 'start' }, { type: 'started' }, event('recording')];

describe('memoReducer', () => {
  // An event is on its way while the user's tap ends the memo.
  it.each<[string, MemoAction[]]>([
    ['saved', [{ type: 'save' }, { type: 'saved' }]],
    ['saved while the app was away', [event('paused', { reason: 'away' }), ended('saved')]],
    ['lost', [{ type: 'save' }, { type: 'save_failed', code: 'ERR_NOT_FOUND' }]],
    ['discarded', [{ type: 'discard' }]],
  ])('a late event never brings back a memo that was %s', (_name, end) => {
    const over = after(...RECORDING, ...end);
    expect(over.phase).toBe('idle');
    for (const phase of ['starting', 'recording', 'paused', 'preview', 'saving'] as const) {
      expect(memoReducer(over, event(phase))).toBe(over);
    }
  });

  it('the cap ends in a preview that can be saved, and saved again after a failure', () => {
    const capped = after(...RECORDING, event('preview', { seconds: 1800, reason: 'capped' }));
    expect(capped).toMatchObject({ phase: 'preview', seconds: 1800, reason: 'capped' });
    expect(memoReducer(capped, { type: 'save' }).phase).toBe('saving');

    const failed = [{ type: 'save' }, { type: 'save_failed', code: 'ERR_IO' }] as const;
    // The recorder's own event comes after the refusal and must not take the error away.
    const kept = [...failed, event('preview', { seconds: 1800 })].reduce(memoReducer, capped);
    expect(kept).toMatchObject({ phase: 'preview', error: 'save_failed' });
    expect(memoReducer(kept, { type: 'save' })).toMatchObject({ phase: 'saving', error: null });
  });

  it('an interruption is a pause, and the recording can go on', () => {
    const paused = after(...RECORDING, event('paused', { reason: 'interrupted' }));
    expect(paused).toMatchObject({ phase: 'paused', seconds: 3, reason: 'interrupted' });
    expect(memoReducer(paused, { type: 'resume' }).phase).toBe('recording');
    // The microphone is still taken: nothing recorded is given up.
    const refused = [{ type: 'resume' }, { type: 'resume_failed', code: 'ERR_MIC_UNAVAILABLE' }];
    expect((refused as MemoAction[]).reduce(memoReducer, paused)).toMatchObject({
      phase: 'paused',
      error: 'unavailable',
    });
  });

  it('a discard that came after a save ends as saved, and never ends the next memo', () => {
    const late: MemoAction = { type: 'already_saved' };
    expect(after(...RECORDING, { type: 'discard' }, late)).toMatchObject({
      phase: 'idle',
      reason: 'saved',
    });
    const next = after(...RECORDING, { type: 'discard' }, { type: 'start' });
    expect(memoReducer(next, late)).toBe(next);
  });

  it("ignores the events of another screen's memo, which end before its own begins", () => {
    const starting = after({ type: 'start' });
    const others = [
      event('recording', { seconds: 60 }),
      event('preview', { seconds: 60 }),
      event('saving', { seconds: 60 }),
      ended('saved'),
      ended('lost'),
    ];
    for (const other of others) expect(memoReducer(starting, other)).toBe(starting);
    expect(memoReducer(starting, { type: 'started' })).toMatchObject({
      phase: 'recording',
      seconds: 0,
      reason: null,
    });
  });
});

it.each([
  [0, '0:00'],
  [2.9, '0:02'],
  [65, '1:05'],
  [1800, '30:00'],
])('formatClock(%d) is %s', (seconds, text) => {
  expect(formatClock(seconds)).toBe(text);
});
