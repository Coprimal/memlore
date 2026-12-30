import { describe, expect, it } from 'vitest';

import tokens from '../theme/tokens.generated.json';

import { contrast, journalChip, journalColors, symbolInk } from './journalColors';

const {
  clayLight,
  clayDark,
  cleanLight,
  cleanDark,
  signatureLight,
  signatureDark,
  onyxLight,
  onyxDark,
} = tokens.themes;

// A journal's colour can be any the user chose on the desktop: extremes, and some between.
const CHOSEN = ['#000000', '#ffffff', '#ffff00', '#00ffff', '#7c3aed', '#10b981', '#ff0000'];

describe('journalColors', () => {
  const { viz1, viz2 } = clayLight.colors;
  const journal = (id: string, color: string | null) =>
    ({ id, color }) as Parameters<typeof journalColors>[0][number];

  // The colour comes from another device: anything but `#rrggbb` would reach the colour maths and the styles.
  it.each([[''], ['red'], ['#fff'], ['#12345g'], ['#ffffff\n'], ['#ffffff;x'], [null]])(
    "takes the theme's colour for %j",
    (color) => {
      const colors = journalColors(
        [journal('own', '#7C3AED'), journal('bad', color)],
        clayLight.colors,
      );
      expect([...colors]).toEqual([
        ['own', '#7C3AED'],
        ['bad', viz2],
      ]);
      expect(journalColors([journal('bad', color)], clayLight.colors).get('bad')).toBe(viz1);
    },
  );
});

describe('symbolInk', () => {
  it.each([
    ['Clay light', clayLight],
    ['Clay dark', clayDark],
    ['Onyx light', onyxLight],
    ['Onyx dark', onyxDark],
  ] as const)('keeps a symbol at 3:1 on a full colour, whatever the colour (%s)', (_, theme) => {
    const { viz1, viz2, viz3, viz4, viz5, viz6 } = theme.colors;
    const { discInk, discInkDark } = theme.material;
    // The greys on both sides of the switch are its worst cases.
    for (const fill of [viz1, viz2, viz3, viz4, viz5, viz6, ...CHOSEN, '#949494', '#959595']) {
      expect(contrast(symbolInk(fill, discInk, discInkDark), fill), fill).toBeGreaterThanOrEqual(3);
    }
  });
});

describe('journalChip', () => {
  it.each([
    ['Clay light', clayLight, 0.16],
    ['Clay dark', clayDark, 0.22],
    ['Clean light', cleanLight, 0.16],
    ['Clean dark', cleanDark, 0.22],
    ['Signature light', signatureLight, 0.16],
    ['Signature dark', signatureDark, 0.22],
    ['Onyx light', onyxLight, 0.16],
    ['Onyx dark', onyxDark, 0.22],
  ] as const)('keeps a name at 4.5:1 on its colour, whatever the colour (%s)', (_, theme, tint) => {
    const { fg, viz1, viz2, viz3, viz4, viz5, viz6 } = theme.colors;
    for (const under of [theme.material.card, theme.material.page]) {
      for (const color of [viz1, viz2, viz3, viz4, viz5, viz6, ...CHOSEN]) {
        const { fill, ink } = journalChip(color, { under, fg, tint });
        expect(contrast(ink, fill), `${color} over ${under}`).toBeGreaterThanOrEqual(4.5);
      }
    }
  });
});
