import type { Journal } from '@/modules/memlore-core';

type VizColors = Record<'viz1' | 'viz2' | 'viz3' | 'viz4' | 'viz5' | 'viz6', string>;

/**
 * Each listed journal's colour by its id: its own when it has one in the
 * engine's hex form, else one of the theme's by its place in the list.
 */
export function journalColors(
  journals: readonly Journal[],
  colors: VizColors,
): Map<string, string> {
  const { viz1, viz2, viz3, viz4, viz5, viz6 } = colors;
  const fallback = [viz1, viz2, viz3, viz4, viz5, viz6];
  return new Map(
    journals.map(({ id, color }, index) => [
      id,
      color && /^#[0-9a-fA-F]{6}$/.test(color) ? color : fallback[index % fallback.length],
    ]),
  );
}
