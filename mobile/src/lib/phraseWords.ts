/** Dots in place of the words, for a parent that forgets them while the card still shows. */
export function coverPhrase(phrase: string): string {
  return phrase.replace(/\S/g, '•');
}

/** The words to show, in order; null while they are covered. `coverPhrase`'s dots are no words. */
export function wordsToShow(phrase: string, visible: boolean): string[] | null {
  if (!visible || /^[•\s]*$/.test(phrase)) return null;
  return phrase.trim().split(/\s+/);
}
