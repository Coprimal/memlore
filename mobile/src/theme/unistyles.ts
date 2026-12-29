import type { BoxShadowValue } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { Skin } from '@/src/lib/skin';
import { readSkin } from '@/src/lib/skinStorage';
import type { DiscHue } from '@/src/theme/discHues';

import tokens from './tokens.generated.json';

// Mobile themes from the desktop design tokens (plan phase 16.2).
// tokens.generated.json is written by `pnpm tokens:export` from
// src/styles/globals.css; never edit it by hand. Colour keys are the desktop
// `--color-*` names in camelCase (`--color-fg-secondary` → `fgSecondary`),
// with the mobile-only WCAG overrides listed in its `mobileOverrides`.
//
// A skin (Clay, Clean, Signature) is data in here and nothing else: a component
// draws what the theme says and never asks which skin it is.
//
// Import this module first in `app/_layout.tsx`: configure must run before any
// route module creates a stylesheet.

type Themes = typeof tokens.themes;
type ClayTokens = Themes['clayLight'] | Themes['clayDark'];
type CleanTokens = Themes['cleanLight'] | Themes['cleanDark'];
type SignatureTokens = Themes['signatureLight'] | Themes['signatureDark'];
type Tokens = ClayTokens | CleanTokens | SignatureTokens;

type Role =
  | 'wordmark'
  | 'screenTitle'
  | 'section'
  | 'entryTitle'
  | 'rowTitle'
  | 'body'
  | 'bodyStrong'
  | 'label'
  | 'button'
  | 'buttonSmall'
  | 'caption'
  | 'tab'
  | 'prose'
  | 'preview';

type Type = Record<
  Role,
  {
    fontFamily: string;
    fontWeight: '400' | '500' | '600' | '700';
    fontSize: number;
    lineHeight: number;
    letterSpacing?: number;
  }
>;

/**
 * Type scale. Every skin has the same line heights, so its rows are as high; and
 * the same faces for what someone wrote or named: Fraunces for the wordmark,
 * screen, entry and row titles, Nunito for entry text. Spread one and add a colour.
 */
const writing = {
  wordmark: { fontFamily: 'Fraunces', fontWeight: '700', fontSize: 40, lineHeight: 46 },
  screenTitle: { fontFamily: 'Fraunces', fontWeight: '700', fontSize: 32, lineHeight: 38 },
  entryTitle: { fontFamily: 'Fraunces', fontWeight: '600', fontSize: 28, lineHeight: 34 },
  rowTitle: { fontFamily: 'Fraunces', fontWeight: '600', fontSize: 19, lineHeight: 25 },
  // The editor's text: `editor/editorCss.ts` repeats these metrics.
  prose: { fontFamily: 'Nunito', fontWeight: '400', fontSize: 17, lineHeight: 25.5 },
  preview: { fontFamily: 'Nunito', fontWeight: '400', fontSize: 16, lineHeight: 23 },
} as const satisfies Partial<Type>;

const clayType: Type = {
  ...writing,
  // Card and group headings, next to a disc.
  section: { fontFamily: 'Fraunces', fontWeight: '600', fontSize: 20, lineHeight: 26 },
  body: { fontFamily: 'Baloo 2', fontWeight: '400', fontSize: 18, lineHeight: 26 },
  bodyStrong: { fontFamily: 'Baloo 2', fontWeight: '600', fontSize: 18, lineHeight: 26 },
  label: { fontFamily: 'Baloo 2', fontWeight: '600', fontSize: 16, lineHeight: 22 },
  // The labels on buttons; `buttonSmall` on the `sm` ones (chips, segments).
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
};

/** Geist reads larger than Baloo 2, so a role is a point smaller; the same keys as Clay's (see `Surface`). `strong` is the weight of a button's label. */
const geistType = (strong: '500' | '600'): Type => ({
  ...writing,
  section: { fontFamily: 'Geist', fontWeight: '600', fontSize: 19, lineHeight: 26 },
  body: { fontFamily: 'Geist', fontWeight: '400', fontSize: 17, lineHeight: 26 },
  bodyStrong: { fontFamily: 'Geist', fontWeight: '600', fontSize: 17, lineHeight: 26 },
  label: { fontFamily: 'Geist', fontWeight: '400', fontSize: 15, lineHeight: 22 },
  button: {
    fontFamily: 'Geist',
    fontWeight: strong,
    fontSize: 16,
    lineHeight: 22,
    letterSpacing: 0,
  },
  buttonSmall: {
    fontFamily: 'Geist',
    fontWeight: strong,
    fontSize: 14,
    lineHeight: 20,
    letterSpacing: 0,
  },
  caption: { fontFamily: 'Geist', fontWeight: '400', fontSize: 13, lineHeight: 20 },
  tab: { fontFamily: 'Geist', fontWeight: '500', fontSize: 12, lineHeight: 16 },
});

/** Heights of the controls (a slab's lip comes on top, see `rise`); `icon` is a round button. */
const control = { sm: 40, md: 52, lg: 58, field: 56, icon: 48, iconSmall: 40 } as const;

/** SF Symbol sizes in the controls. */
const symbol = { sm: 18, md: 22 } as const;

/** A disc's diameter: `md` in a header or row, `lg` in an empty state. Its symbol is half as big. */
const disc = { md: 40, lg: 72 } as const;

/** The screen's side margins, a card's padding, a row's least height. */
const layout = { gutter: 20, card: 20, row: 64 } as const;

/** How strong a disc's hue is under its symbol: `DISC_TINT` in export-design-tokens.mjs checks it. */
const DISC_TINT = { light: 0.16, dark: 0.22 } as const;

export type Scheme = keyof typeof DISC_TINT;

/** What a surface is painted with: none of it takes room. */
type Paint = {
  backgroundColor?: string;
  experimental_backgroundImage?: string;
  boxShadow?: BoxShadowValue[];
};

/**
 * A paint that a stylesheet spreads. Both keys in every skin: Unistyles sets what a new
 * theme has and never takes back what it has not, so a key that is missing keeps the
 * value of the skin before.
 */
type Surface = Required<Pick<Paint, 'backgroundColor' | 'boxShadow'>>;

/** What a pressable control is made of (`ui/Slab.tsx`), and the colour of the label on it. */
type SlabMaterial = {
  face: Paint;
  /** The edge under the face, which the press pushes it onto; null on a flat control. */
  lip: Paint | null;
  /** Over the face while it is pressed. */
  pressed: Paint;
  label: string;
};

/**
 * `raised` is a round button or a chip, `selected` a chip that is on, `toggled` a
 * key that stays down while its format is on (the editor's toolbar), `tab` the
 * selected tab; `ghost` has no face until it is pressed.
 */
export type SlabVariant =
  | 'primary'
  | 'secondary'
  | 'raised'
  | 'selected'
  | 'danger'
  | 'outline'
  | 'toggled'
  | 'tab'
  | 'ghost';

/**
 * A skin's materials as ready style sets, composed here and only here: the
 * server pass of the Release build turns theme arrays into plain objects, so
 * a component must never build, map or filter a shadow (mobile/CLAUDE.md).
 */
type Material = {
  slab: Record<SlabVariant, SlabMaterial>;
  /** The size of a pressed control: a flat one shrinks a little, a clay one sinks (`rise`). */
  pressScale: number;
  /** The soft shadow around a slab with a lip, the one of chips, and what is left under a sunk one. */
  ambient: Paint;
  ambientSmall: Paint;
  ambientPressed: Paint;
  /** A field; `rest` also a notice. */
  well: { rest: Surface; focus: Surface };
  /** A group of rows: not pressable. */
  panel: Surface;
  /** The card of a bottom sheet. */
  sheet: Surface;
  /** What stands over a screen: the tab bar, the editor's toolbar. */
  bar: Surface;
  barLip: Paint | null;
  /** From the page's colour to nothing, over what scrolls out under a header or a bar. */
  fadeDown: string;
  fadeUp: string;
  /** The favourite star. */
  star: string;
  segmented: {
    track: Surface;
    thumb: Paint;
    thumbLip: Paint | null;
    label: string;
    selected: string;
  };
  toggle: {
    track: Surface;
    trackOn: Paint;
    knob: Paint;
    knobOn: Paint;
    lip: Paint | null;
    lipOn: Paint | null;
  };
  /** How strong a hue is under its symbol; `ownTint` for a colour of the user's own (a journal's). */
  discTint: number;
  discOwnTint: number;
  /** The hues a disc can take: which meaning has which is in `discHues.ts`. */
  hues: Record<DiscHue, string>;
};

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

// To the same colour with no alpha: a fade to `transparent` goes through grey on iOS.
const fades = (page: string) => ({
  fadeDown: `linear-gradient(180deg, ${page} 0%, ${page}00 100%)`,
  fadeUp: `linear-gradient(0deg, ${page} 0%, ${page} 50%, ${page}00 100%)`,
});

const hues = (c: Tokens['colors']): Material['hues'] => ({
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
});

/**
 * Clay: a slab is two layers, the `lip` and the `face` over it that sinks by
 * `rise` when pressed, in a soft shadow; a well is sunk into the page.
 */
function clayMaterial({ colors: c, material: m }: ClayTokens, scheme: Scheme): Material {
  const neutral: SlabMaterial = {
    face: {
      backgroundColor: m.secondary,
      experimental_backgroundImage: `linear-gradient(180deg, ${m.neuHi} 0%, ${m.neuHi.slice(0, 7)}00 42%)`,
      boxShadow: [inset(1, 0, m.neuHi)],
    },
    lip: { backgroundColor: m.slabDeep },
    pressed: { boxShadow: [inset(3, 7, m.neuPress)] },
    label: m.secondaryInk,
  };
  const cta: SlabMaterial = {
    face: { backgroundColor: m.ctaFace },
    lip: { backgroundColor: m.ctaLip },
    pressed: {},
    label: m.ctaInk,
  };
  const well = {
    backgroundColor: m.well,
    boxShadow: [inset(2, 5, m.neuPress), ring(1.5, c.borderDefault)],
  };
  const panel = {
    backgroundColor: m.card,
    boxShadow: [inset(1, 0, m.neuHi), drop(10, 24, m.amb)],
  };
  // The switch's knob, cream in both themes.
  const knob = { backgroundColor: scheme === 'dark' ? c.fg : c.fgInverse };
  return {
    slab: {
      primary: cta,
      secondary: neutral,
      raised: neutral,
      selected: cta,
      danger: {
        face: { backgroundColor: m.dangerFace },
        lip: { backgroundColor: m.dangerLip },
        pressed: {},
        label: m.dangerInk,
      },
      outline: {
        face: { backgroundColor: m.card, boxShadow: [ring(1.5, m.outlineRing)] },
        lip: { backgroundColor: m.outlineLip },
        pressed: { boxShadow: [inset(3, 7, m.neuPress)] },
        label: c.accentText,
      },
      toggled: {
        face: { backgroundColor: m.accentWash },
        lip: { backgroundColor: m.slabDeep },
        pressed: { boxShadow: [inset(3, 7, m.neuPress), ring(1, m.outlineRing)] },
        label: c.accentText,
      },
      // Never the accent: under 4.5:1 on the dark slab.
      tab: { ...neutral, label: c.fg },
      // Not `secondary`: on Clay dark `accentText` on it is under 4.5:1.
      ghost: {
        face: {},
        lip: null,
        pressed: { backgroundColor: m.neu, boxShadow: [inset(3, 7, m.neuPress)] },
        label: c.accentText,
      },
    },
    pressScale: 1,
    ambient: { boxShadow: [drop(12, 18, m.amb)] },
    ambientSmall: { boxShadow: [drop(6, 10, m.amb)] },
    ambientPressed: { boxShadow: [drop(2, 8, m.amb)] },
    well: {
      rest: well,
      focus: { ...well, boxShadow: [inset(2, 5, m.neuPress), ring(2, c.focusRing)] },
    },
    panel,
    sheet: panel,
    bar: panel,
    barLip: { backgroundColor: m.slabDeep },
    ...fades(m.page),
    star: m.star,
    segmented: {
      track: { ...well, backgroundColor: m.track },
      thumb: { backgroundColor: m.thumb },
      thumbLip: { backgroundColor: m.ctaLip },
      label: c.fgSecondary,
      selected: m.thumbInk,
    },
    toggle: {
      track: { ...well, backgroundColor: m.track },
      trackOn: { backgroundColor: m.ctaFace, boxShadow: [inset(2, 5, m.neuPress)] },
      knob,
      knobOn: knob,
      lip: { backgroundColor: m.slabDeep },
      lipOn: { backgroundColor: m.ctaLip },
    },
    discTint: DISC_TINT[scheme],
    discOwnTint: DISC_TINT[scheme],
    hues: hues(c),
  };
}

/**
 * The flat controls of Signature and Clean: a face with a line inside its edge,
 * and a shade over it while it is pressed. `primary` is what their skin fills
 * its main button with, `danger` its last one.
 */
function flatControls(
  { colors: c, material: m }: CleanTokens | SignatureTokens,
  primary: Paint,
  danger: Paint,
) {
  const flat = (face: Paint, label: string, pressed: Paint): SlabMaterial => ({
    face,
    lip: null,
    pressed,
    label,
  });
  const line = [ring(1, m.controlRing)];
  const shade = { backgroundColor: m.pressShade };
  const fill = { backgroundColor: c.surfaceControl, boxShadow: line };
  const raised = flat({ backgroundColor: m.raised, boxShadow: line }, m.raisedInk, fill);
  return {
    slab: {
      primary: flat(primary, m.ctaInk, shade),
      secondary: flat({ backgroundColor: m.secondary, boxShadow: line }, m.secondaryInk, shade),
      raised,
      selected: flat(
        { backgroundColor: m.accentWash, boxShadow: [ring(1, m.selectedRing)] },
        c.accentText,
        shade,
      ),
      danger: flat(danger, m.dangerInk, shade),
      outline: raised,
      toggled: flat({ backgroundColor: m.accentWash }, c.accentText, {}),
      tab: flat({ backgroundColor: m.accentWash }, c.accentText, shade),
      ghost: flat({}, c.accentText, { backgroundColor: c.surfaceControl }),
    },
    pressScale: 0.97,
    ambient: {},
    ambientSmall: {},
    ambientPressed: {},
    well: {
      rest: { backgroundColor: m.well, boxShadow: line },
      focus: { backgroundColor: m.well, boxShadow: [ring(2, c.focusRing)] },
    },
    barLip: null,
    star: m.star,
    segmented: {
      track: { backgroundColor: m.track, boxShadow: [ring(1, c.borderDefault)] },
      thumb: { backgroundColor: m.thumb, boxShadow: line },
      thumbLip: null,
      label: c.fgSecondary,
      selected: m.thumbInk,
    },
    toggle: {
      track: { backgroundColor: c.surfaceHi, boxShadow: line },
      trackOn: primary,
      knob: { backgroundColor: c.fgMuted },
      knobOn: { backgroundColor: c.fgInverse },
      lip: null,
      lipOn: null,
    },
  } satisfies Partial<Material>;
}

/** Signature: cards lifted off a tinted canvas, pills, and the accent's gradient on what is primary. */
function signatureMaterial(t: SignatureTokens, scheme: Scheme): Material {
  const { colors: c, material: m, elevation } = t;
  const sweep = `linear-gradient(${m.ctaAngle}deg, ${m.ctaStart} 0%, ${m.ctaEnd} 100%)`;
  const line = ring(1, c.borderCard);
  const controls = flatControls(
    t,
    { backgroundColor: m.ctaFace, experimental_backgroundImage: sweep, boxShadow: m.glow },
    { backgroundColor: m.dangerFace, boxShadow: [ring(1, m.dangerRing)] },
  );
  return {
    ...controls,
    toggle: {
      ...controls.toggle,
      trackOn: { backgroundColor: m.ctaFace, experimental_backgroundImage: sweep },
    },
    panel: { backgroundColor: m.card, boxShadow: [line, ...elevation[2]] },
    // The canvas again, so that the groups in a sheet are cards on it too.
    sheet: { backgroundColor: m.page, boxShadow: elevation[4] },
    bar: { backgroundColor: m.card, boxShadow: [line, ...elevation[3]] },
    ...fades(m.page),
    discTint: DISC_TINT[scheme],
    discOwnTint: DISC_TINT[scheme],
    hues: hues(c),
  };
}

/** Clean: one surface, groups in an outline, one solid accent. */
function cleanMaterial(t: CleanTokens, scheme: Scheme): Material {
  const { colors: c, material: m, elevation } = t;
  const controls = flatControls(
    t,
    { backgroundColor: m.ctaFace },
    { backgroundColor: m.dangerFace },
  );
  const panel = { backgroundColor: m.card, boxShadow: [ring(1, c.borderCard)] };
  return {
    ...controls,
    slab: { ...controls.slab, tab: { ...controls.slab.ghost, label: c.fg } },
    panel,
    sheet: { backgroundColor: m.page, boxShadow: elevation[4] },
    bar: panel,
    ...fades(m.page),
    // Bare symbols in one grey; what deletes stays red. A journal's own colour says which it is.
    discTint: 0,
    discOwnTint: DISC_TINT[scheme],
    hues: {
      ochre: c.fgSecondary,
      violet: c.fgSecondary,
      teal: c.fgSecondary,
      green: c.fgSecondary,
      rose: c.fgSecondary,
      blue: c.fgSecondary,
      accent: c.fgSecondary,
      danger: c.dangerText,
      success: c.fgSecondary,
      warning: c.fgSecondary,
    },
  };
}

/** Corners by what they are on: a button, a field, a block of text; `chip` is a pill at any height, `tile` a picture. */
type Shape = Record<'control' | 'field' | 'area' | 'chip' | 'panel' | 'sheet' | 'tile', number>;

type TabBarShape = {
  /** Across the whole width and down to the screen's edge, or floating above it. */
  docked: boolean;
  /** Without the lip. */
  height: number;
  /** Between the bar and the tabs in it. */
  padding: number;
};

const FLOATING: TabBarShape = { docked: false, height: 66, padding: 6 };
const DOCKED: TabBarShape = { docked: true, height: 58, padding: 4 };

function makeTheme(
  t: Tokens,
  skin: {
    name: Skin;
    material: Material;
    shape: Shape;
    type: Type;
    /** How far a slab stands out: its lip, and how deep a press sinks it. `sm` also for chips and thumbs. */
    rise: { sm: number; md: number };
    /** What moves a text down to the middle of its line: Baloo 2 sits high in it (`sm`: captions, tabs). */
    textDrop: { sm: number; md: number };
    tabBar: TabBarShape;
  },
) {
  const { page, card, paper, rowPressed } = t.material;
  const colors: Themes['clayLight']['colors'] = t.colors;
  const { tabBar, rise } = skin;
  /** How far above the screen's bottom edge the tab bar stands: clear of the home indicator. */
  const tabBarBottom = (insetBottom: number) =>
    tabBar.docked ? insetBottom : Math.max(insetBottom - 8, 12);
  return {
    ...skin,
    // `page` is a screen's background, `card` a group's, `paper` what an entry is written on.
    colors: { ...colors, page, card, paper, rowPressed },
    radii: t.radii.high,
    control,
    symbol,
    disc,
    layout,
    tabBarBottom,
    /** What a tab's list leaves free under its last row, so that it clears the tab bar. */
    tabBarRoom: (insetBottom: number) => tabBarBottom(insetBottom) + tabBar.height + rise.md + 16,
    // Spacing scale step, the same 0.25rem (4px) as the desktop's Tailwind.
    space: (n: number) => n * 4,
  };
}

type AppTheme = ReturnType<typeof makeTheme>;

const FLAT = { rise: { sm: 0, md: 0 }, textDrop: { sm: 0, md: 0 } };

function clayTheme(t: ClayTokens, scheme: Scheme): AppTheme {
  const { xl } = t.radii.high;
  return makeTheme(t, {
    name: 'clay',
    material: clayMaterial(t, scheme),
    shape: { control: xl, field: xl, area: xl, chip: 999, panel: 28, sheet: 32, tile: 14 },
    type: clayType,
    rise: { sm: 3, md: 4 },
    textDrop: { sm: 1, md: 2 },
    tabBar: FLOATING,
  });
}

function cleanTheme(t: CleanTokens, scheme: Scheme): AppTheme {
  // The desktop's middle level: its `high` one would make every button a pill, as Signature's are.
  const { button, sm } = t.radii.medium;
  return makeTheme(t, {
    ...FLAT,
    name: 'clean',
    material: cleanMaterial(t, scheme),
    shape: {
      control: button,
      field: button,
      area: button,
      chip: 999,
      panel: 14,
      sheet: 20,
      tile: sm,
    },
    type: geistType('500'),
    tabBar: DOCKED,
  });
}

function signatureTheme(t: SignatureTokens, scheme: Scheme): AppTheme {
  const { button, xl, '2xl': area } = t.radii.high;
  return makeTheme(t, {
    ...FLAT,
    name: 'signature',
    material: signatureMaterial(t, scheme),
    shape: { control: button, field: button, area, chip: 999, panel: 20, sheet: 28, tile: xl },
    type: geistType('600'),
    tabBar: FLOATING,
  });
}

const { themes } = tokens;

/** Every skin in light and dark. Components read the live theme; only the picker draws from this map. */
export const SKIN_THEMES: Record<Skin, Record<Scheme, AppTheme>> = {
  clay: {
    light: clayTheme(themes.clayLight, 'light'),
    dark: clayTheme(themes.clayDark, 'dark'),
  },
  clean: {
    light: cleanTheme(themes.cleanLight, 'light'),
    dark: cleanTheme(themes.cleanDark, 'dark'),
  },
  signature: {
    light: signatureTheme(themes.signatureLight, 'light'),
    dark: signatureTheme(themes.signatureDark, 'dark'),
  },
};

// The stored skin, before the first frame. `light` and `dark` follow the phone;
// `setSkin` (src/hooks/useSkin.ts) replaces what they hold.
const appThemes = SKIN_THEMES[readSkin()];

type AppThemes = typeof appThemes;

declare module 'react-native-unistyles' {
  export interface UnistylesThemes extends AppThemes {}
}

StyleSheet.configure({
  themes: appThemes,
  settings: { adaptiveThemes: true },
});
