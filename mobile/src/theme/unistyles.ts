import type { BoxShadowValue } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { Skin } from '@/src/lib/skin';
import { readSkin } from '@/src/lib/skinStorage';
import { symbolInk } from '@/src/lib/journalColors';
import { DISC_HUES, type DiscHue } from '@/src/theme/discHues';

import tokens from './tokens.generated.json';

// Mobile themes from the desktop design tokens (plan phase 16.2).
// tokens.generated.json is written by `pnpm tokens:export` from
// src/styles/globals.css and, for the skins' colours, from the palettes in the script
// itself; never edit it by hand. Colour keys are the desktop `--color-*` names in
// camelCase (`--color-fg-secondary` → `fgSecondary`).
//
// A skin (Clay, Clean, Signature, Onyx) is data in here and nothing else: a component
// draws what the theme says and never asks which skin it is. The app is dark only, whatever
// the phone's appearance: a skin is one theme.
//
// Import this module first in `app/_layout.tsx`: configure must run before any
// route module creates a stylesheet.

type Themes = typeof tokens.themes;
type ClayTokens = Themes['clayDark'];
type CleanTokens = Themes['cleanDark'];
type SignatureTokens = Themes['signatureDark'];
type OnyxTokens = Themes['onyxDark'];
type Tokens = ClayTokens | CleanTokens | SignatureTokens | OnyxTokens;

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

type Face = {
  fontFamily: string;
  fontWeight: '400' | '500' | '600' | '700';
  fontSize: number;
  lineHeight: number;
};

/** The roles that set their tracking. */
type TrackedRole = 'button' | 'buttonSmall';

/**
 * A role has the same keys in every skin (see `Surface`), so all of them track it or none does.
 * Not 0 for the others: on iOS any number, 0 too, turns off the font's own kerning.
 */
type Type = Record<Exclude<Role, TrackedRole>, Face> &
  Record<TrackedRole, Face & { letterSpacing: number }>;

/**
 * Type scale. Every skin has the same line heights, so its rows are as high; and all but
 * Onyx the same faces for what someone wrote or named: Fraunces for the wordmark,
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

/**
 * `NaN` is React Native's own "not set": the font keeps its kerning (measured: as wide as with no
 * key, where 0 is 4 % wider), and as a value it still replaces the skin before's.
 */
const NATURAL_TRACKING = NaN;

/** Onyx: the phone's own font for everything, in Baloo 2's sizes or a point less. */
const systemFace = (
  fontSize: number,
  lineHeight: number,
  fontWeight: Face['fontWeight'],
): Face => ({ fontFamily: 'System', fontWeight, fontSize, lineHeight });
const systemType: Type = {
  wordmark: systemFace(40, 46, '700'),
  screenTitle: systemFace(32, 38, '700'),
  entryTitle: systemFace(28, 34, '700'),
  rowTitle: systemFace(19, 25, '600'),
  prose: systemFace(17, 25.5, '400'),
  preview: systemFace(16, 23, '400'),
  section: systemFace(20, 26, '700'),
  body: systemFace(17, 26, '400'),
  bodyStrong: systemFace(17, 26, '600'),
  label: systemFace(15, 22, '600'),
  button: { ...systemFace(17, 22, '600'), letterSpacing: NATURAL_TRACKING },
  buttonSmall: { ...systemFace(15, 20, '600'), letterSpacing: NATURAL_TRACKING },
  caption: systemFace(14, 20, '400'),
  tab: systemFace(12, 16, '600'),
};

/** How large a big role gets with the phone's text size, in points. */
const TYPE_CEILING = 58;

/** `maxFontSizeMultiplier` of a title's role (wordmark, screen title, section, a row's name), in every skin's size of it. */
export function typeCap(fontSize: number): number {
  return Math.max(1, TYPE_CEILING / fontSize);
}

/** Heights of the controls (a slab's lip comes on top, see `rise`); `icon` is a round button, `mood` one of the mood sheet's faces. */
const control = { sm: 40, md: 52, lg: 58, field: 56, icon: 48, iconSmall: 40, mood: 88 } as const;

/** SF Symbol sizes in the controls. */
const symbol = { sm: 18, md: 22 } as const;

/** A disc's size: `md` in a header or row, `lg` in an empty state, `mood` under an entry's emoji. Its symbol is half as big. */
const disc = { md: 40, lg: 72, mood: 28 } as const;

/** The screen's side margins, a card's padding, a row's least height, the space between two cards of a list, how wide the action under a swiped card is, an entry's photo in a list. */
const layout = { gutter: 20, card: 20, row: 64, gap: 12, swipe: 84, thumb: 88 } as const;

/** How strong a journal's colour is under its name: `OWN_TINT` in export-design-tokens.mjs checks it. */
const OWN_TINT = 0.22;

/**
 * What a surface is painted with: none of it takes room. The image is a gradient over the
 * colour, whose stops can be in px to end at the same depth on every surface; a light along the
 * top edge is an inset shadow (`inset`).
 */
type Paint = {
  backgroundColor?: string;
  experimental_backgroundImage?: string;
  boxShadow?: BoxShadowValue[];
};

/**
 * A paint that a stylesheet spreads. Every key in every skin: Unistyles sets what a new
 * theme has and never takes back what it has not, so a key that is missing keeps the
 * value of the skin before.
 */
type Surface = Required<Paint>;

/** A symbol's disc: what is under it, and the symbol's own colour. */
type DiscMaterial = { base: Surface; ink: string };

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
 * selected tab and `tabRest` the others; `ghost` has no face until it is pressed.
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
  | 'tabRest'
  | 'ghost';

/**
 * A skin's materials as ready style sets, composed here and only here: the
 * server pass of the Release build turns theme arrays into plain objects, so
 * a component must never build, map or filter a shadow (mobile/CLAUDE.md).
 */
type Material = {
  /** A tag's chip spreads the face of `outline` in a stylesheet. */
  slab: Record<SlabVariant, SlabMaterial> & { outline: { face: Surface } };
  /** The size of a pressed control: a flat one shrinks a little, a clay one sinks (`rise`). */
  pressScale: number;
  /** A field in a card. */
  well: { rest: Surface; focus: Surface };
  /** A search field, which stands on the page or on a sheet, above its results. */
  search: { rest: Surface; focus: Surface };
  /** A message in a box: its tone is in its fill and its symbol. */
  notice: { warning: Surface; danger: Surface };
  /** A group of rows: not pressable. */
  panel: Surface;
  /** A panel that is drawn in slices, one per row: nothing in it may start again in each. */
  slice: Surface;
  /** A bottom sheet: groups in it are `panel`s, and its fields stand in one. */
  sheet: Surface;
  /** Over the screen behind a sheet. */
  scrim: string;
  /** The editor's toolbar, which floats over the entry. */
  bar: Surface;
  /** The tab bar where it floats; its labels are those of the slabs `tab` and `tabRest`. */
  tabBar: Surface;
  /** A choice shown as a picture (the skins): the ring is the choice's only line. */
  tile: { rest: Surface; selected: Surface };
  /** A tab's header: from the accent's tint to the page's colour, which its lower edge meets. */
  headerWash: string;
  /** The same tint over the top of a whole screen (a form's), down into the page's colour. */
  backdrop: string;
  /** From the page's colour to nothing, over what scrolls out under a header or a bar. */
  fadeDown: string;
  fadeUp: string;
  /** The favourite star. */
  star: string;
  /** Under an entry's mood. */
  mood: string;
  /** What a list row uncovers when it is swiped: a plate, and the round button on it. Flat, for its window would cut a shadow. */
  swipe: Record<'favorite' | 'trash', { plate: Surface; button: Surface; ink: string }>;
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
  /** The discs by hue: which meaning has which is in `discHues.ts`. */
  discs: Record<DiscHue, DiscMaterial>;
  /**
   * A disc in a colour of the user's own (a journal's), `#rrggbb`. It may be any colour, so a
   * skin whose hues are symbols on a face of its own still fills this one.
   */
  ownDisc: (color: string) => DiscMaterial;
  /** How strong such a colour is under the journal's name. */
  ownTint: number;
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

/** A surface of one colour: 'none' and not a missing key, see `Surface`. */
const plain = (backgroundColor: string, boxShadow: BoxShadowValue[] = []): Surface => ({
  backgroundColor,
  experimental_backgroundImage: 'none',
  boxShadow,
});

/** How deep a card's gradient goes: in points, so that a long card looks like a short one. */
const CARD_SHINE = 88;

/** A card, a little lighter at its top. */
const shine = (top: string, base: string, boxShadow: BoxShadowValue[]): Surface => ({
  backgroundColor: base,
  experimental_backgroundImage: `linear-gradient(180deg, ${top} 0px, ${base} ${CARD_SHINE}px)`,
  boxShadow,
});

/** What is primary or chosen: from one hue to the next. */
const sweep = (m: (ClayTokens | CleanTokens | SignatureTokens)['material']) => ({
  backgroundColor: m.ctaFace,
  experimental_backgroundImage: `linear-gradient(${m.ctaAngle}deg, ${m.ctaStart} 0%, ${m.ctaEnd} 100%)`,
});

/** The two ends of a disc's colour, from its top left to its bottom right. */
type Ends = readonly [from: string, to: string];

const discFill = ([from, to]: Ends, boxShadow: BoxShadowValue[] = []): Surface => ({
  backgroundColor: from,
  experimental_backgroundImage: `linear-gradient(135deg, ${from} 0%, ${to} 100%)`,
  boxShadow,
});

// A fade goes to the same colour with no alpha: one to `transparent` goes through grey on iOS.
const pageImages = ({ page, pageTop }: { page: string; pageTop: string }) => ({
  headerWash: `linear-gradient(180deg, ${pageTop} 0%, ${page} 100%)`,
  backdrop: `linear-gradient(165deg, ${pageTop} 0%, ${page} 45%, ${page} 100%)`,
  fadeDown: `linear-gradient(180deg, ${page} 0%, ${page}00 100%)`,
  fadeUp: `linear-gradient(0deg, ${page} 0%, ${page} 70%, ${page}00 100%)`,
});

const discs = (paint: (hue: DiscHue) => DiscMaterial) =>
  Object.fromEntries(DISC_HUES.map((hue) => [hue, paint(hue)])) as Material['discs'];

/** The star's yellow and the red of a delete, on the fill of the notice in the same tone. */
const swipe = (m: Tokens['material'], notice: Material['notice']): Material['swipe'] => ({
  favorite: { plate: notice.warning, button: plain(m.star), ink: m.discInkDark },
  trash: { plate: notice.danger, button: plain(m.dangerFace), ink: m.dangerInk },
});

/** `#rrggbb` at that opacity. */
const alpha = (color: string, opacity: number) =>
  color +
  Math.round(opacity * 255)
    .toString(16)
    .padStart(2, '0');

/**
 * Clay, "ink and oat": pillowy charcoal cards on a soft black page, a light along their top edge, and
 * fills instead of outlines. A slab is two layers, the `lip` and the `face` over it that sinks
 * by `rise` when pressed; a coloured one is a pastel, under a dark label.
 */
function clayMaterial({ colors: c, material: m }: ClayTokens): Material {
  const press = { boxShadow: [inset(3, 7, m.press)] };
  /** A slab in a full colour: it catches the light. */
  const bright = (face: Paint, lip: string, label: string): SlabMaterial => ({
    face: { ...face, boxShadow: [inset(1, 0, m.shine)] },
    lip: { backgroundColor: lip },
    pressed: press,
    label,
  });
  const accent = sweep(m);
  const cta = bright(accent, m.ctaLip, m.ctaInk);
  const wash: SlabMaterial = {
    face: plain(m.secondary),
    lip: { backgroundColor: m.washLip },
    pressed: press,
    label: m.secondaryInk,
  };
  const pillow = (color: string) => plain(color, [inset(1, 0, m.cardHi)]);
  const raised: SlabMaterial = {
    face: pillow(m.raised),
    lip: { backgroundColor: m.raisedLip },
    pressed: press,
    label: m.raisedInk,
  };
  const well = plain(m.well);
  const panel = shine(m.cardTop, m.card, [inset(1, 0, m.cardHi)]);
  const notice = { warning: plain(m.noticeWarning), danger: plain(m.noticeDanger) };
  const fills: Record<DiscHue, Ends> = {
    ochre: [m.hueButter, m.hueButterEnd],
    violet: [m.hueLilac, m.hueLilacEnd],
    teal: [m.hueSky, m.hueSkyEnd],
    green: [m.hueMint, m.hueMintEnd],
    rose: [m.huePeach, m.huePeachEnd],
    pink: [m.huePink, m.huePinkEnd],
    blue: [m.hueSky, m.hueSkyEnd],
    accent: [m.ctaStart, m.ctaEnd],
    danger: [m.dangerFace, m.dangerEnd],
    success: [m.hueMint, m.hueMintEnd],
    warning: [m.huePeach, m.huePeachEnd],
  };
  /** Along the top edge of a squircle. */
  const discLight = [inset(1, 0, m.shine)];
  const ghost = { ...wash, face: {}, lip: null, pressed: { backgroundColor: m.accentWash } };
  const outline = { ...wash, face: plain(m.secondary) };
  return {
    slab: {
      primary: cta,
      secondary: wash,
      raised,
      // As a segmented control's thumb: a wash is too close to the chips that are off.
      selected: cta,
      danger: bright({ backgroundColor: m.dangerFace }, m.dangerLip, m.dangerInk),
      outline,
      toggled: { ...wash, face: plain(m.toggled), pressed: {} },
      // The primary's sweep, as a chip that is chosen; no lip in the bar.
      tab: { ...cta, lip: null },
      tabRest: { ...ghost, label: m.tabInk },
      ghost,
    },
    pressScale: 1,
    well: { rest: well, focus: { ...well, boxShadow: [ring(2, c.focusRing)] } },
    search: { rest: panel, focus: { ...panel, boxShadow: [ring(2, c.focusRing)] } },
    notice,
    panel,
    slice: pillow(m.card),
    sheet: pillow(m.sheet),
    scrim: m.scrim,
    bar: pillow(m.bar),
    tabBar: pillow(m.tabBar),
    tile: {
      rest: plain(m.track),
      selected: plain(m.accentWash, [ring(2.5, c.accent)]),
    },
    ...pageImages(m),
    star: m.star,
    mood: m.mood,
    swipe: swipe(m, notice),
    segmented: {
      track: plain(m.track),
      thumb: cta.face,
      thumbLip: cta.lip,
      label: c.fgSecondary,
      selected: m.thumbInk,
    },
    toggle: {
      track: plain(m.toggleTrack),
      trackOn: accent,
      knob: { backgroundColor: m.knob },
      knobOn: { backgroundColor: m.knobOn },
      lip: { backgroundColor: m.toggleLip },
      lipOn: { backgroundColor: m.ctaLip },
    },
    discs: discs((hue) => ({ base: discFill(fills[hue], discLight), ink: m.discInkDark })),
    ownDisc: (color) => ({
      base: plain(color, discLight),
      ink: symbolInk(color, m.discInk, m.discInkDark),
    }),
    ownTint: OWN_TINT,
  };
}

/**
 * The flat controls of Signature, Clean and Onyx: a face and no lip, with a shade over it while
 * it is pressed. `primary` is what their skin fills its main button with, `danger` its last
 * one, `chosen` what is selected among others; `cast` is under what stands out (`raised`).
 */
function flatControls(
  { colors: c, material: m }: CleanTokens | SignatureTokens | OnyxTokens,
  {
    primary,
    danger,
    chosen,
    cast,
  }: Record<'primary' | 'danger' | 'chosen', Paint> & {
    cast: BoxShadowValue[];
  },
) {
  const flat = (face: Paint, label: string, pressed: Paint): SlabMaterial => ({
    face,
    lip: null,
    pressed,
    label,
  });
  const shade = { backgroundColor: m.press };
  const washFace = plain(m.secondary);
  const wash = flat(washFace, m.secondaryInk, shade);
  const ghost = flat({}, c.accentText, { backgroundColor: m.accentWash });
  const selected = flat(chosen, m.ctaInk, shade);
  const well = plain(m.well);
  const notice = { warning: plain(m.noticeWarning), danger: plain(m.noticeDanger) };
  return {
    slab: {
      primary: flat(primary, m.ctaInk, shade),
      secondary: wash,
      raised: flat({ backgroundColor: m.raised, boxShadow: cast }, m.raisedInk, shade),
      selected,
      danger: flat(danger, m.dangerInk, shade),
      outline: { ...wash, face: washFace },
      toggled: { ...selected, pressed: {} },
      tab: selected,
      tabRest: { ...ghost, label: m.tabInk },
      ghost,
    },
    pressScale: 0.97,
    well: { rest: well, focus: { ...well, boxShadow: [ring(2, c.focusRing)] } },
    scrim: m.scrim,
    notice,
    swipe: swipe(m, notice),
    tile: {
      rest: plain(m.track),
      selected: plain(m.accentWash, [ring(2.5, c.accent)]),
    },
    ...pageImages(m),
    star: m.star,
    mood: m.mood,
    segmented: {
      track: plain(m.track),
      thumb: chosen,
      thumbLip: null,
      label: c.fgSecondary,
      selected: m.thumbInk,
    },
    toggle: {
      track: plain(m.toggleTrack),
      trackOn: chosen,
      knob: { backgroundColor: m.knob },
      knobOn: { backgroundColor: m.knobOn },
      lip: null,
      lipOn: null,
    },
    ownTint: OWN_TINT,
  } satisfies Partial<Material>;
}

/**
 * Signature, "aurora": cards that float over a night blue in a faint glow, and a sweep of one blue
 * on what is primary or chosen, which lights up what is under it.
 */
function signatureMaterial(t: SignatureTokens): Material {
  const { colors: c, material: m } = t;
  const accent = sweep(m);
  const fills: Record<DiscHue, Ends> = {
    ochre: [m.hueAmber, m.hueAmberEnd],
    violet: [m.hueViolet, m.hueVioletEnd],
    teal: [m.hueTeal, m.hueTealEnd],
    green: [m.hueGreen, m.hueGreenEnd],
    rose: [m.hueRose, m.hueRoseEnd],
    pink: [m.huePink, m.huePinkEnd],
    blue: [m.hueBlue, m.hueBlueEnd],
    accent: [m.ctaStart, m.ctaEnd],
    danger: [m.dangerFace, m.dangerEnd],
    success: [m.hueGreen, m.hueGreenEnd],
    warning: [m.hueAmber, m.hueAmberEnd],
  };
  /** Under a circle, in its own colour. */
  const lit = (color: string) => [drop(4, 12, alpha(color, 0.32))];
  const light = inset(1, 0, m.cardHi);
  const lifted = [light, drop(8, 24, m.glowCard)];
  const card = (boxShadow: BoxShadowValue[]) => shine(m.card, m.cardEnd, boxShadow);
  const controls = flatControls(t, {
    primary: { ...accent, boxShadow: [drop(8, 20, m.glow)] },
    danger: { backgroundColor: m.dangerFace, boxShadow: [drop(8, 20, m.glowDanger)] },
    chosen: { ...accent, boxShadow: [drop(3, 10, m.glow)] },
    cast: [light],
  });
  return {
    ...controls,
    search: { rest: card(lifted), focus: card([ring(2, c.focusRing), ...lifted]) },
    panel: card(lifted),
    slice: plain(m.card, lifted),
    sheet: plain(m.sheet, [light]),
    bar: plain(m.bar, [light]),
    tabBar: plain(m.tabBar, [light]),
    discs: discs((hue) => {
      const [from] = fills[hue];
      return {
        base: discFill(fills[hue], lit(from)),
        // Dark on the amber and on the sweep.
        ink: symbolInk(from, m.discInk, m.discInkDark),
      };
    }),
    ownDisc: (color) => ({
      base: plain(color, lit(color)),
      ink: symbolInk(color, m.discInk, m.discInkDark),
    }),
  };
}

/** Clean, "graphite": groups in cool dark greys, one blue from light to deeper; nothing is cast, and no edge is lit. */
function cleanMaterial(t: CleanTokens): Material {
  const { colors: c, material: m } = t;
  const accent = { ...sweep(m), boxShadow: [] };
  const controls = flatControls(t, {
    primary: accent,
    danger: plain(m.dangerFace),
    chosen: accent,
    cast: [],
  });
  const card = shine(m.cardTop, m.card, []);
  // As in iOS's own Settings.
  const fills: Record<DiscHue, Ends> = {
    ochre: [m.hueOrange, m.hueOrangeEnd],
    violet: [m.hueIndigo, m.hueIndigoEnd],
    teal: [m.hueTeal, m.hueTealEnd],
    green: [m.hueGreen, m.hueGreenEnd],
    rose: [m.huePink, m.huePinkEnd],
    pink: [m.huePurple, m.huePurpleEnd],
    blue: [m.hueBlue, m.hueBlueEnd],
    accent: [m.hueBlue, m.hueBlueEnd],
    danger: [m.dangerFace, m.dangerEnd],
    success: [m.hueGreen, m.hueGreenEnd],
    warning: [m.hueGray, m.hueGrayEnd],
  };
  return {
    ...controls,
    search: { rest: card, focus: { ...card, boxShadow: [ring(2, c.focusRing)] } },
    panel: card,
    slice: plain(m.card),
    sheet: plain(m.sheet),
    bar: plain(m.bar),
    tabBar: plain(m.tabBar),
    discs: discs((hue) => ({ base: discFill(fills[hue]), ink: m.discInk })),
    ownDisc: (color) => ({ base: plain(color), ink: symbolInk(color, m.discInk, m.discInkDark) }),
  };
}

/**
 * Onyx, "pearl on graphite": soft, glossy neutral greys, lit from above. A vertical gradient, a
 * light 1 pt high on the top edge and a black shadow; every surface is opaque. The action is
 * pearl.
 */
function onyxMaterial(t: OnyxTokens): Material {
  const { colors: c, material: m } = t;
  const gloss = (stops: string, end: string, boxShadow: BoxShadowValue[]): Surface => ({
    backgroundColor: end,
    experimental_backgroundImage: `linear-gradient(180deg, ${stops})`,
    boxShadow,
  });
  const cta = (...cast: BoxShadowValue[]) =>
    gloss(`${m.ctaTop} 0%, ${m.ctaMid} 45%, ${m.ctaEnd} 100%`, m.ctaFace, [
      inset(1, 0, m.ctaHi),
      ...cast,
    ]);
  const controls = flatControls(t, {
    primary: cta(drop(8, 18, m.glow)),
    danger: gloss(`${m.dangerTop} 0%, ${m.dangerFace} 45%, ${m.dangerEnd} 100%`, m.dangerFace, [
      inset(1, 0, m.dangerHi),
      drop(8, 18, m.glowDanger),
    ]),
    chosen: cta(drop(3, 8, m.glow)),
    cast: [],
  });
  const { slab } = controls;
  const soft = { backgroundColor: c.accentSoft };
  const lifted = [drop(10, 26, m.shadeCard), drop(2, 5, m.shadeNear)];
  const card = (...ring: BoxShadowValue[]) =>
    shine(m.cardTop, m.card, [...ring, inset(1, 0, m.cardHi), ...lifted]);
  const inks: Record<DiscHue, string> = {
    ochre: m.hueAmber,
    violet: m.hueViolet,
    teal: m.hueTeal,
    green: m.hueGreen,
    rose: m.hueRose,
    pink: m.huePink,
    blue: m.hueBlue,
    accent: m.hueAccent,
    danger: m.hueDanger,
    success: m.hueGreen,
    warning: m.hueAmber,
  };
  const tileLight = [inset(1, 0, m.discHi), drop(3, 8, m.shadeButton)];
  const darkTile = gloss(`${m.discTop} 0%, ${m.discEnd} 100%`, m.discEnd, tileLight);
  return {
    ...controls,
    slab: {
      ...slab,
      // What is glossy goes flat and to its darkest end while it is pressed.
      primary: { ...slab.primary, pressed: { backgroundColor: m.ctaEnd } },
      selected: { ...slab.selected, pressed: { backgroundColor: m.ctaEnd } },
      danger: { ...slab.danger, pressed: { backgroundColor: m.dangerEnd } },
      secondary: { ...slab.secondary, pressed: soft },
      outline: { ...slab.outline, pressed: soft },
      raised: {
        ...slab.raised,
        face: gloss(`${m.raisedTop} 0%, ${m.raised} 100%`, m.raised, [
          inset(1, 0, m.raisedHi),
          drop(6, 14, m.shadeButton),
        ]),
        pressed: { backgroundColor: m.secondary },
      },
      tab: {
        ...slab.selected,
        face: gloss(`${m.tabSelTop} 0%, ${m.tabSel} 45%, ${m.tabSelEnd} 100%`, m.tabSel, [
          drop(3, 8, m.glow),
        ]),
        pressed: { backgroundColor: m.tabSelEnd },
        label: m.tabSelInk,
      },
      tabRest: { ...slab.tabRest, pressed: { backgroundColor: m.press } },
    },
    search: { rest: card(), focus: card(ring(2, c.focusRing)) },
    panel: card(),
    slice: plain(m.card, lifted),
    sheet: plain(m.sheet, lifted),
    bar: plain(m.bar, [
      inset(1, 0, m.raisedHi),
      drop(6, 14, m.shadeButton),
      drop(2, 5, m.shadeNear),
    ]),
    tabBar: gloss(`${m.tabBarTop} 0%, ${m.tabBar} 100%`, m.tabBar, [
      inset(1, 0, m.tabBarHi),
      drop(12, 28, m.shadeBar),
    ]),
    discs: discs((hue) => ({ base: darkTile, ink: inks[hue] })),
    ownDisc: (color) => ({
      base: plain(color, tileLight),
      ink: symbolInk(color, m.discInk, m.discInkDark),
    }),
  };
}

/** Corners by what they are on: a button (`CAPSULE` in every skin), a field, a search field (a capsule too), a block of text; `chip` is a pill at any height, `tile` a picture, `disc` a symbol's. */
type Shape = Record<
  'control' | 'field' | 'search' | 'area' | 'chip' | 'panel' | 'sheet' | 'tile' | 'disc',
  number
>;

/**
 * A button's corner: half the height of a one-line button at the largest text size (95 pt), so that
 * one is always a capsule. A label that wraps, or stands under its symbol (`ActionButton`), makes a
 * taller button, whose corners stop here: as round as half its height they would cut into the text.
 */
const CAPSULE = 48;

type TabBarShape = {
  /** Across the whole width and down to the screen's edge, or floating above it. */
  docked: boolean;
  height: number;
  /** Between the bar and the tabs in it. */
  padding: number;
};

const FLOATING: TabBarShape = { docked: false, height: 66, padding: 6 };
const DOCKED: TabBarShape = { docked: true, height: 58, padding: 4 };

/**
 * The face of an entry's text in the editor's web page, which sees no font of the app: a family
 * whose files the page brings itself (`editor/editorFonts.ts`), or, when it is not `embedded`,
 * a CSS family that is there already. The native text of an entry is `type.prose`, the same face.
 */
type EditorFont = { family: string; embedded: boolean };

const NUNITO: EditorFont = { family: writing.prose.fontFamily, embedded: true };
/** What `System` is in CSS. */
const SYSTEM: EditorFont = { family: '-apple-system', embedded: false };

function makeTheme(
  t: Tokens,
  skin: {
    name: Skin;
    material: Material;
    shape: Shape;
    type: Type;
    editorFont: EditorFont;
    /** How far a slab stands out: its lip, and how deep a press sinks it. `sm` also for chips and thumbs. */
    rise: { sm: number; md: number };
    /** What moves a text down to the middle of its line: Baloo 2 sits high in it (`sm`: captions, tabs). */
    textDrop: { sm: number; md: number };
    tabBar: TabBarShape;
    /** Between chips and an opaque view under them (the entry's page), which cuts their shadow. */
    chipRoom: number;
  },
) {
  const { page, card, paper, rowPressed } = t.material;
  const colors: Themes['clayDark']['colors'] = t.colors;
  const { tabBar } = skin;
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
    tabBarRoom: (insetBottom: number) => tabBarBottom(insetBottom) + tabBar.height + 20,
    // Spacing scale step, the same 0.25rem (4px) as the desktop's Tailwind.
    space: (n: number) => n * 4,
  };
}

type AppTheme = ReturnType<typeof makeTheme>;

/** Under most skins' chips. */
const CHIP_ROOM = 8;

const FLAT = { rise: { sm: 0, md: 0 }, textDrop: { sm: 0, md: 0 } };

function clayTheme(t: ClayTokens): AppTheme {
  const { xl } = t.radii.high;
  return makeTheme(t, {
    name: 'clay',
    material: clayMaterial(t),
    shape: {
      control: CAPSULE,
      field: xl,
      search: 999,
      area: xl,
      chip: 999,
      panel: 26,
      sheet: 32,
      tile: 18,
      disc: 12,
    },
    type: clayType,
    editorFont: NUNITO,
    rise: { sm: 3, md: 4 },
    textDrop: { sm: 1, md: 2 },
    tabBar: FLOATING,
    chipRoom: CHIP_ROOM,
  });
}

function cleanTheme(t: CleanTokens): AppTheme {
  return makeTheme(t, {
    ...FLAT,
    name: 'clean',
    material: cleanMaterial(t),
    shape: {
      control: CAPSULE,
      field: 16,
      search: 999,
      area: 16,
      chip: 999,
      panel: 22,
      sheet: 28,
      tile: 14,
      disc: 10,
    },
    type: geistType('500'),
    editorFont: NUNITO,
    tabBar: DOCKED,
    chipRoom: CHIP_ROOM,
  });
}

function signatureTheme(t: SignatureTokens): AppTheme {
  const { button } = t.radii.high;
  return makeTheme(t, {
    ...FLAT,
    name: 'signature',
    material: signatureMaterial(t),
    shape: {
      control: CAPSULE,
      field: button,
      search: 999,
      area: 22,
      chip: 999,
      panel: 26,
      sheet: 34,
      tile: 16,
      disc: 999,
    },
    type: geistType('600'),
    editorFont: NUNITO,
    tabBar: FLOATING,
    chipRoom: CHIP_ROOM,
  });
}

function onyxTheme(t: OnyxTokens): AppTheme {
  return makeTheme(t, {
    ...FLAT,
    name: 'onyx',
    material: onyxMaterial(t),
    shape: {
      control: CAPSULE,
      field: 16,
      search: 999,
      area: 16,
      chip: 999,
      panel: 20,
      sheet: 34,
      tile: 14,
      disc: 11,
    },
    type: systemType,
    editorFont: SYSTEM,
    tabBar: FLOATING,
    // Its shadow falls lower.
    chipRoom: 16,
  });
}

const { themes } = tokens;

/** Every skin's theme. Components read the live theme; only the picker draws from this map. */
export const SKIN_THEMES: Record<Skin, AppTheme> = {
  clay: clayTheme(themes.clayDark),
  clean: cleanTheme(themes.cleanDark),
  signature: signatureTheme(themes.signatureDark),
  onyx: onyxTheme(themes.onyxDark),
};

// The stored skin, before the first frame. `dark` is the only theme, so it is on whatever the
// phone's appearance; `setSkin` (src/hooks/useSkin.ts) replaces what it holds.
const appThemes = { dark: SKIN_THEMES[readSkin()] };

type AppThemes = typeof appThemes;

declare module 'react-native-unistyles' {
  export interface UnistylesThemes extends AppThemes {}
}

StyleSheet.configure({ themes: appThemes });
