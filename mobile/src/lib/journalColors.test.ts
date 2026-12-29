import { describe, expect, it } from 'vitest';

import tokens from '../theme/tokens.generated.json';

import { contrast, journalChip } from './journalColors';

const { clayLight, clayDark, cleanLight, cleanDark, signatureLight, signatureDark } = tokens.themes;

// A journal's colour can be any the user chose on the desktop: extremes, and some between.
const CHOSEN = ['#000000', '#ffffff', '#ffff00', '#00ffff', '#7c3aed', '#10b981', '#ff0000'];

describe('journalChip', () => {
  it.each([
    ['Clay light', clayLight, 0.16],
    ['Clay dark', clayDark, 0.22],
    ['Clean light', cleanLight, 0.16],
    ['Clean dark', cleanDark, 0.22],
    ['Signature light', signatureLight, 0.16],
    ['Signature dark', signatureDark, 0.22],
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
