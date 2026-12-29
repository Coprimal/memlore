import type { BoxShadowValue, TextStyle } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import tokens from './tokens.generated.json';

// Mobile themes from the desktop design tokens (plan phase 16.2).
// tokens.generated.json is written by `pnpm tokens:export` from
// src/styles/globals.css; never edit it by hand. Colour keys are the desktop
// `--color-*` names in camelCase (`--color-fg-secondary` → `fgSecondary`),
// with the mobile-only WCAG overrides listed in its `mobileOverrides`.
//
// Import this module first in `app/_layout.tsx`: configure must run before any
// route module creates a stylesheet.

type ThemeName = keyof typeof tokens.themes;
type ThemeTokens = (typeof tokens.themes)[ThemeName];

/** Mirrors src/lib/designSystem.ts DEFAULT_CORNER_RADIUS. */
const DEFAULT_CORNER_RADIUS = 'high';

/**
 * Type scale, the same in every theme: Baloo 2 for the UI, Fraunces for the
 * wordmark, headings and entry titles, Nunito for entry text. Spread one and
 * add a colour.
 */
const type = {
  wordmark: { fontFamily: 'Fraunces', fontWeight: '700', fontSize: 40, lineHeight: 46 },
  screenTitle: { fontFamily: 'Fraunces', fontWeight: '700', fontSize: 32, lineHeight: 38 },
  // Card and group headings, next to a disc.
  section: { fontFamily: 'Fraunces', fontWeight: '600', fontSize: 20, lineHeight: 26 },
  entryTitle: { fontFamily: 'Fraunces', fontWeight: '600', fontSize: 28, lineHeight: 34 },
  rowTitle: { fontFamily: 'Fraunces', fontWeight: '600', fontSize: 19, lineHeight: 25 },
  body: { fontFamily: 'Baloo 2', fontWeight: '400', fontSize: 18, lineHeight: 26 },
  bodyStrong: { fontFamily: 'Baloo 2', fontWeight: '600', fontSize: 18, lineHeight: 26 },
  label: { fontFamily: 'Baloo 2', fontWeight: '600', fontSize: 16, lineHeight: 22 },
  // The labels on slabs; `buttonSmall` on the `sm` ones (chips, segments).
  button: {
    fontFamily: 'Baloo 2',
    fontWeight: '700',
    fontSize: 17,
    lineHeight: 22,
    letterSpacing: 0.2,
  },
  buttonSmall: {
    fontFamily: 'Baloo 2',
    fontWeight: '700',
    fontSize: 15,
    lineHeight: 20,
    letterSpacing: 0.2,
  },
  // Nothing smaller but the tab labels.
  caption: { fontFamily: 'Baloo 2', fontWeight: '500', fontSize: 14, lineHeight: 20 },
  tab: { fontFamily: 'Baloo 2', fontWeight: '600', fontSize: 12, lineHeight: 16 },
  // The editor's text: `editor/editorCss.ts` repeats these metrics.
  prose: { fontFamily: 'Nunito', fontWeight: '400', fontSize: 17, lineHeight: 25.5 },
  preview: { fontFamily: 'Nunito', fontWeight: '400', fontSize: 16, lineHeight: 23 },
} as const satisfies Record<string, TextStyle>;

/** Heights of the controls (a slab's lip comes on top, see `rise`); `icon` is a round button. */
const control = { sm: 40, md: 52, lg: 58, field: 56, icon: 48, iconSmall: 40 } as const;

/** How far a slab stands out: its lip, and how deep a press sinks it. `sm` also for chips and thumbs. */
const rise = { sm: 3, md: 4 } as const;

/** SF Symbol sizes in the controls. */
const symbol = { sm: 18, md: 22 } as const;

/** A disc's diameter: `md` in a header or row, `lg` in an empty state. Its symbol is half as big. */
const disc = { md: 40, lg: 72 } as const;

/** The screen's side margins, a card's padding, a row's least height. */
const layout = { gutter: 20, card: 20, row: 64 } as const;

/**
 * The floating tab bar (`ui/TabBar.tsx`): its height without the lip, and the
 * room between it and the tab chips in it.
 */
const tabBar = { height: 66, padding: 6 } as const;

/** How far above the screen's bottom edge the tab bar stands: clear of the home indicator. */
const tabBarBottom = (insetBottom: number) => Math.max(insetBottom - 8, 12);

/** How strong a disc's hue is under its symbol: `DISC_TINT` in export-design-tokens.mjs checks it. */
const DISC_TINT = { light: 0.16, dark: 0.22 } as const;

type Scheme = keyof typeof DISC_TINT;

/**
 * The clay materials as ready style sets, composed here and only here: the
 * server pass of the Release build turns theme arrays into plain objects, so
 * a component must never build, map or filter a shadow (mobile/CLAUDE.md).
 *
 * A slab is two layers (`ui/Slab.tsx`): the `lip`, and the `face` over it that
 * sinks by `rise` when pressed. `ambient` is the soft shadow around it,
 * `ambientSmall` the one of chips, and `pressed` the shade inside a sunk face.
 */
function makeClay({ colors: c, clay }: ThemeTokens, scheme: Scheme) {
  // The same colour with no alpha: a fade to `transparent` goes through grey on iOS.
  const sheen = `linear-gradient(180deg, ${clay.neuHi} 0%, ${clay.neuHi.slice(0, 7)}00 42%)`;
  const neutral = {
    face: {
      backgroundColor: clay.buttonSlab,
      experimental_backgroundImage: sheen,
      boxShadow: [inset(1, 0, clay.neuHi)],
    },
    lip: { backgroundColor: clay.slabDeep },
    pressed: { boxShadow: [inset(3, 7, clay.neuPress)] },
    label: c.fgSecondary,
  };
  return {
    slab: {
      primary: {
        face: { backgroundColor: clay.ctaFace },
        lip: { backgroundColor: clay.ctaLip },
        pressed: {},
        label: clay.ctaInk,
      },
      secondary: neutral,
      danger: {
        face: { backgroundColor: clay.dangerFace },
        lip: { backgroundColor: clay.dangerLip },
        pressed: {},
        label: clay.ctaInk,
      },
      outline: {
        face: { backgroundColor: c.elevated, boxShadow: [ring(1.5, clay.outlineRing)] },
        lip: { backgroundColor: clay.outlineLip },
        pressed: { boxShadow: [inset(3, 7, clay.neuPress)] },
        label: c.accentText,
      },
      // A key that stays down while its format is on (the editor's toolbar).
      toggled: {
        face: { backgroundColor: clay.accentWash },
        lip: { backgroundColor: clay.slabDeep },
        pressed: { boxShadow: [inset(3, 7, clay.neuPress), ring(1, clay.outlineRing)] },
        label: c.accentText,
      },
      // Not `buttonSlab`: on Clay dark `accentText` on it is under 4.5:1.
      ghost: {
        pressed: { backgroundColor: clay.neu, boxShadow: [inset(3, 7, clay.neuPress)] },
        label: c.accentText,
      },
    },
    ambient: { boxShadow: [drop(12, 18, clay.amb)] },
    ambientSmall: { boxShadow: [drop(6, 10, clay.amb)] },
    // What is left of the ambient shadow under a sunk slab.
    ambientPressed: { boxShadow: [drop(2, 8, clay.amb)] },
    well: {
      rest: {
        backgroundColor: c.app,
        boxShadow: [inset(2, 5, clay.neuPress), ring(1.5, c.borderDefault)],
      },
      focus: {
        backgroundColor: c.app,
        boxShadow: [inset(2, 5, clay.neuPress), ring(2, c.focusRing)],
      },
    },
    panel: {
      backgroundColor: c.elevated,
      boxShadow: [inset(1, 0, clay.neuHi), drop(10, 24, clay.amb)],
    },
    panelLip: { backgroundColor: clay.slabDeep },
    // From the page's colour to nothing, over what scrolls out under a header or a bar.
    fadeDown: `linear-gradient(180deg, ${c.panel1} 0%, ${c.panel1}00 100%)`,
    fadeUp: `linear-gradient(0deg, ${c.panel1} 0%, ${c.panel1} 50%, ${c.panel1}00 100%)`,
    // The favourite star: `warningText` is too brown on Clay, `warning` too pale.
    star: c.emotionNeutral,
    // The groove a thumb slides in: a segmented control, a switch (`trackOn` while on).
    track: {
      backgroundColor: c.app,
      boxShadow: [inset(2, 5, clay.neuPress), ring(1.5, c.borderDefault)],
    },
    trackOn: { backgroundColor: clay.ctaFace, boxShadow: [inset(2, 5, clay.neuPress)] },
    // The switch's knob, cream in both themes.
    thumb: {
      face: { backgroundColor: scheme === 'dark' ? c.fg : c.fgInverse },
      lip: { backgroundColor: clay.slabDeep },
      lipOn: { backgroundColor: clay.ctaLip },
    },
    discTint: DISC_TINT[scheme],
    // The hues a disc can take: which meaning has which is in `discHues.ts`.
    hues: {
      ochre: c.viz1,
      violet: c.viz2,
      teal: c.viz3,
      green: c.viz4,
      rose: c.viz5,
      blue: c.viz6,
      accent: c.accentText,
      danger: c.dangerText,
      success: c.successText,
      warning: c.warningText,
    },
  } as const;
}

function shadow(offsetY: number, blurRadius: number, spreadDistance: number, color: string) {
  return { offsetX: 0, offsetY, blurRadius, spreadDistance, color };
}

const drop = (offsetY: number, blur: number, color: string): BoxShadowValue =>
  shadow(offsetY, blur, 0, color);
const inset = (offsetY: number, blur: number, color: string): BoxShadowValue => ({
  ...shadow(offsetY, blur, 0, color),
  inset: true,
});
/** A line inside the edge, which takes no room (a border would). */
const ring = (width: number, color: string): BoxShadowValue => ({
  ...shadow(0, 0, width, color),
  inset: true,
});

function makeTheme(t: ThemeTokens, scheme: Scheme) {
  const radii = t.radii[DEFAULT_CORNER_RADIUS];
  return {
    colors: t.colors,
    radii,
    // Corners by what they are on. `chip` is a pill at any height, `tile` a picture.
    shape: { control: radii.xl, chip: 999, panel: 28, sheet: 32, tile: 14 },
    clay: makeClay(t, scheme),
    control,
    rise,
    symbol,
    disc,
    layout,
    tabBar,
    tabBarBottom,
    /** What a tab's list leaves free under its last row, so that it clears the tab bar. */
    tabBarRoom: (insetBottom: number) => tabBarBottom(insetBottom) + tabBar.height + rise.md + 16,
    // RN `boxShadow` arrays (elev-1 … elev-4).
    elevation: t.elevation,
    // The desktop's family stacks; the font files are embedded by the `expo-font` plugin (app.config.ts).
    fonts: t.fonts,
    type,
    // Spacing scale step, the same 0.25rem (4px) as the desktop's Tailwind.
    space: (n: number) => n * 4,
  };
}

const appThemes = {
  // Adaptive light/dark follow the OS appearance with the default design
  // system, Clay (src/lib/designSystem.ts DEFAULT_DESIGN_SYSTEM).
  light: makeTheme(tokens.themes.clayLight, 'light'),
  dark: makeTheme(tokens.themes.clayDark, 'dark'),
  signatureLight: makeTheme(tokens.themes.signatureLight, 'light'),
  signatureDark: makeTheme(tokens.themes.signatureDark, 'dark'),
  signatureDarkSoft: makeTheme(tokens.themes.signatureDarkSoft, 'dark'),
  signatureDarkLumen: makeTheme(tokens.themes.signatureDarkLumen, 'dark'),
  cleanLight: makeTheme(tokens.themes.cleanLight, 'light'),
  cleanDark: makeTheme(tokens.themes.cleanDark, 'dark'),
  clayLight: makeTheme(tokens.themes.clayLight, 'light'),
  clayDark: makeTheme(tokens.themes.clayDark, 'dark'),
};

type AppThemes = typeof appThemes;

declare module 'react-native-unistyles' {
  export interface UnistylesThemes extends AppThemes {}
}

StyleSheet.configure({
  themes: appThemes,
  settings: { adaptiveThemes: true },
});
