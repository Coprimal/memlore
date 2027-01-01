import { describe, expect, it } from 'vitest';

import { coverPhrase, wordsToShow } from './phraseWords';

// The public BIP39 test vector, never a real phrase.
const PHRASE = `${'abandon '.repeat(23)}art`;

describe('wordsToShow', () => {
  it('gives the words in order only while they may be seen', () => {
    expect(wordsToShow(`  ${PHRASE}\n`, true)).toEqual([...Array(23).fill('abandon'), 'art']);
  });

  it.each([
    ['the screen is covered', PHRASE, false],
    ['the parent forgot the words', coverPhrase(PHRASE), true],
    ['there is no phrase', '', true],
    ['only blanks', ' \n ', true],
  ])('gives no word when %s', (_case, phrase, visible) => {
    expect(wordsToShow(phrase, visible)).toBeNull();
  });

  it('covers every letter and keeps the 24 groups', () => {
    const covered = coverPhrase(PHRASE);
    expect(covered).not.toMatch(/[a-z]/);
    expect(covered.split(' ')).toHaveLength(24);
  });
});
