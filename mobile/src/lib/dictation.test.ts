import { describe, expect, it } from 'vitest';
import type {
  DictationEvent,
  DictationLanguage,
  DictationLanguageState,
} from '@/modules/memlore-core';
import {
  type DictationAction,
  dictationReducer,
  type DictationView,
  dropsPendingStart,
  NO_DICTATION,
  pickLanguage,
  textToInsert,
} from './dictation';

/** Runs the actions as the hook does: the view at the end, and the text the entry got. */
function run(...actions: DictationAction[]): { view: DictationView; inserted: string[] } {
  const inserted: string[] = [];
  const view = actions.reduce((before, action) => {
    const text = action.type === 'event' ? textToInsert(before, action.event) : null;
    if (text !== null) inserted.push(text);
    return dictationReducer(before, action);
  }, NO_DICTATION);
  return { view, inserted };
}

const say = (session: number, kind: 'partial' | 'final', text: string): DictationAction => ({
  type: 'event',
  event: { session, kind, text, reason: null },
});
const ended = (session: number, reason: DictationEvent['reason']): DictationAction => ({
  type: 'event',
  event: { session, kind: 'ended', text: '', reason },
});
const START: DictationAction = { type: 'start', language: 'en' };
const listen = (session: number): DictationAction[] => [
  START,
  { type: 'chosen', language: 'en', state: 'ready' },
  { type: 'started', session },
];
const CANCEL: DictationAction = { type: 'cancel', notice: null };

describe('dictationReducer', () => {
  it.each<[string, DictationAction[]]>([
    ['cancelled', [CANCEL]],
    ['cancelled while it stopped', [{ type: 'stop', next: null }, CANCEL]],
    ['ended by a lock', [ended(1, 'privacy')]],
    ['followed by a start', [CANCEL, START]],
    ['followed by another session', [CANCEL, ...listen(2)]],
  ])('the text of a session that was %s never reaches the entry', (_name, end) => {
    const before = run(...listen(1), say(1, 'final', 'one'), say(1, 'partial', 'two'), ...end);
    const late = [say(1, 'partial', 'two'), say(1, 'final', 'two'), ended(1, 'stopped')];
    expect(run(...listen(1), say(1, 'final', 'one'), ...end, ...late)).toEqual(before);
    expect(before.inserted).toEqual(['one']);
  });

  it('nor does that of a start that was stopped when it already listened', () => {
    const { view, inserted } = run(START, { type: 'stop', next: null }, say(1, 'final', 'one'));
    expect(view.phase).toBe('idle');
    expect(inserted).toEqual([]);
  });

  it('a stop keeps the last words, and a switch starts only after them', () => {
    const switched = [...listen(1), { type: 'stop', next: 'vi' } as const];
    const { view, inserted } = run(...switched, say(1, 'final', 'last'), ended(1, 'stopped'));
    expect(inserted).toEqual(['last']);
    expect(view).toMatchObject({ phase: 'starting', language: 'vi', session: null });
    // A lock came first: the microphone does not open again.
    expect(run(...switched, ended(1, 'privacy')).view).toMatchObject({
      phase: 'idle',
      notice: 'privacy',
    });
  });

  it('a stop while a switch waits keeps the last words, and nothing starts', () => {
    const { view, inserted } = run(
      ...listen(1),
      { type: 'stop', next: 'vi' },
      { type: 'stop', next: null },
      say(1, 'final', 'last'),
      ended(1, 'stopped'),
    );
    expect(inserted).toEqual(['last']);
    expect(view.phase).toBe('idle');
  });

  it('a switch during starting to a language that needs a download cancels the first start', () => {
    const pending = [START, { type: 'chosen', language: 'en', state: 'ready' } as const];
    const change: DictationAction = { type: 'start', language: 'vi' };
    expect(dropsPendingStart(run(...pending).view, change)).toBe(true);
    const { view } = run(...pending, change, { type: 'chosen', language: 'vi', state: 'download' });
    expect(view).toMatchObject({ phase: 'download', language: 'vi' });
    // From here nothing of native runs.
    expect(dropsPendingStart(view, START)).toBe(false);
  });

  it.each<[string, DictationAction[]]>([
    ['a final text', [say(1, 'final', 'one two')]],
    ...(['stopped', 'silence', 'no_sound', 'interrupted', 'failed', 'privacy', null] as const).map(
      (reason): [string, DictationAction[]] => [`the end: ${reason}`, [ended(1, reason)]],
    ),
    ['a switch', [{ type: 'stop', next: 'vi' }, ended(1, 'stopped')]],
    ['a cancel', [CANCEL]],
    ['an entry that turned read-only', [{ type: 'cancel', notice: 'read_only' }]],
  ])('the partial text is empty after %s', (_name, end) => {
    const heard = [...listen(1), say(1, 'partial', 'one')];
    expect(run(...heard).view.partial).toBe('one');
    expect(run(...heard, ...end).view.partial).toBe('');
  });
});

// Saved, app, en, vi, expected.
type State = DictationLanguageState;
it.each<[unknown, string, State, State, DictationLanguage | null]>([
  // The saved one, then the app's, unless the phone does not have it.
  ['vi', 'en', 'ready', 'ready', 'vi'],
  ['vi', 'en', 'ready', 'download', 'vi'],
  ['vi', 'en', 'download', 'unavailable', 'en'],
  [undefined, 'vi', 'ready', 'download', 'vi'],
  ['fr', 'en', 'download', 'ready', 'en'],
  // The other one only when it is ready.
  [undefined, 'en', 'unavailable', 'ready', 'vi'],
  [undefined, 'en', 'unavailable', 'download', null],
  ['en', 'en', 'unavailable', 'download', null],
  ['vi', 'vi', 'download', 'unavailable', null],
  ['vi', 'en', 'unavailable', 'unavailable', null],
])('pickLanguage: saved %s, app %s, en %s, vi %s: %s', (saved, app, en, vi, expected) => {
  expect(pickLanguage(saved, app, { en, vi })).toBe(expected);
});
