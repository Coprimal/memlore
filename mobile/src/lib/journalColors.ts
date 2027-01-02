import type { Journal } from '@/modules/memlore-core';

type JournalThemeColors = Record<
  'accent' | 'viz1' | 'viz2' | 'viz3' | 'viz4' | 'viz5' | 'viz6',
  string
>;

/**
 * The colours a journal can be given, in the desktop's order: a copy of `PRESET_COLORS` in the
 * desktop's `src/lib/journalColors.ts` (Metro does not watch that folder), change both together.
 * `name` is the key of its translated name.
 */
export const PRESET_COLORS = [
  { hex: '#7C3AED', name: 'purple' },
  { hex: '#DB2777', name: 'pink' },
  { hex: '#0EA5E9', name: 'blue' },
  { hex: '#10B981', name: 'green' },
  { hex: '#F59E0B', name: 'amber' },
  { hex: '#EF4444', name: 'red' },
  { hex: '#8B5CF6', name: 'violet' },
  { hex: '#06B6D4', name: 'cyan' },
] as const;

/** What the engine gives the first journal: nobody chose it, so it is only painted over, never rewritten. */
const STARTER_COLOR = '#4f46e5';

/**
 * Each listed journal's colour by its id: its own when it has one in the
 * engine's hex form (the accent for the starter journal's), else one of the
 * theme's by its place in the list.
 */
export function journalColors(
  journals: readonly Journal[],
  colors: JournalThemeColors,
): Map<string, string> {
  const { accent, viz1, viz2, viz3, viz4, viz5, viz6 } = colors;
  const fallback = [viz1, viz2, viz3, viz4, viz5, viz6];
  return new Map(
    journals.map(({ id, color }, index) => {
      if (color?.toLowerCase() === STARTER_COLOR) return [id, accent];
      return [
        id,
        color && /^#[0-9a-fA-F]{6}$/.test(color) ? color : fallback[index % fallback.length],
      ];
    }),
  );
}

type Rgb = [number, number, number];

const toRgb = (hex: string): Rgb => [
  parseInt(hex.slice(1, 3), 16),
  parseInt(hex.slice(3, 5), 16),
  parseInt(hex.slice(5, 7), 16),
];
const toHex = (rgb: Rgb) =>
  `#${rgb.map((channel) => Math.round(channel).toString(16).padStart(2, '0')).join('')}`;

/** `share` of `a` on what is left of `b`. */
const mix = (a: Rgb, b: Rgb, share: number): Rgb => [
  a[0] * share + b[0] * (1 - share),
  a[1] * share + b[1] * (1 - share),
  a[2] * share + b[2] * (1 - share),
];

/** WCAG relative luminance. */
function luminance(rgb: Rgb): number {
  const [r, g, b] = rgb.map((channel) => {
    const c = channel / 255;
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

export function contrast(a: string, b: string): number {
  const [low, high] = [luminance(toRgb(a)), luminance(toRgb(b))].sort((x, y) => x - y);
  return (high + 0.05) / (low + 0.05);
}

/** The symbol on a full colour: `light` where it is at 3:1 on it (WCAG 1.4.11), else `dark`. Every argument is `#rrggbb`. */
export function symbolInk(fill: string, light: string, dark: string): string {
  return contrast(light, fill) >= 3 ? light : dark;
}

/**
 * A journal's chip: its colour at `tint` over `under`, and its name in the same colour,
 * mixed toward the text's `fg` only as far as WCAG AA (4.5:1) asks. The colour can be any
 * the user chose. Every argument is `#rrggbb`.
 */
export function journalChip(
  color: string,
  { under, fg, tint }: { under: string; fg: string; tint: number },
): { fill: string; ink: string } {
  const [own, text] = [toRgb(color), toRgb(fg)];
  const fill = toHex(mix(own, toRgb(under), tint));
  for (let share = 1; share > 0; share -= 0.05) {
    const ink = toHex(mix(own, text, share));
    if (contrast(ink, fill) >= 4.5) return { fill, ink };
  }
  return { fill, ink: fg };
}
