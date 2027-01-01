import { expect, it, vi } from 'vitest';
import { shouldSpeak } from './useAnnounce';

vi.mock('react-native', () => ({ AccessibilityInfo: {} }));

// A form's own check can refuse the same thing twice: same text, no change of state. It was
// silent the second time.
it.each([
  ['a first message', { message: null }, { message: 'short', attempt: 1 }, true],
  ['another message', { message: 'short', attempt: 1 }, { message: 'other', attempt: 1 }, true],
  ['the same again', { message: 'short', attempt: 1 }, { message: 'short', attempt: 1 }, false],
  ['a new attempt', { message: 'short', attempt: 1 }, { message: 'short', attempt: 2 }, true],
  ['one with no message', { message: 'short', attempt: 1 }, { message: null, attempt: 2 }, false],
  ['the same after null', { message: null, attempt: 2 }, { message: 'short', attempt: 2 }, true],
])('%s', (_name, spoken, next, speaks) => {
  expect(shouldSpeak(spoken, next)).toBe(speaks);
});
