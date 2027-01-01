import { useWindowDimensions } from 'react-native';

/** From here rows and headers stack what they have side by side: the largest size that is not an accessibility one. */
const LARGE_TEXT = 1.35;

/** `maxFontSizeMultiplier` of a label in a control that cannot grow: a sheet's buttons, a chip, a segment. */
export const CONTROL_TEXT_CAP = 1.6;

/**
 * The phone's text size is large enough for the stacked layouts. From React Native's own scale
 * and not Unistyles' `rt.fontScale`, which is smaller than what texts are drawn with at the
 * accessibility sizes.
 */
export function useLargeText(): boolean {
  return useWindowDimensions().fontScale >= LARGE_TEXT;
}
