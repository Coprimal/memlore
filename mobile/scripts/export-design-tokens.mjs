#!/usr/bin/env node
// Export the desktop design tokens (src/styles/globals.css) for the mobile
// Unistyles themes (plan phase 16.1). Writes mobile/src/theme/tokens.generated.json.
//
//   pnpm tokens:export            write the JSON
//   pnpm tokens:export --check    exit 1 when the JSON is stale
//
// Both modes print the WCAG table and exit 1 when a declared pair is below
// 4.5:1, or 3:1 for a symbol (the CLAUDE.md contrast guard, run as a script).
//
// How the CSS is read: rule blocks are collected by selector, never by line
// number. Only the token blocks count (`@theme`, `:root`, `.dark`,
// `.dark.surface-soft`, `.dark.surface-lumen`, `:root.ds-clean`,
// `:root.dark.ds-clean`, `:root.ds-clay`, `:root.dark.ds-clay`, and their
// `.rad-medium` / `.rad-high` forms). Several blocks share a selector; each
// theme takes them through the real cascade (specificity, then source order),
// with `@theme` as the lowest layer and Tailwind's `@theme default` (the
// radius ladder Signature does not restate) below it. A custom property an
// exported token needs that no block defines is an error.
//
// Clay's colours are mobile's own (CLAY_PALETTE): the desktop's Clay is warm
// paper with muted accents, and on the phone the user asked for a brighter, livelier
// app with fewer outlines (2026-12-29). Its radii and fonts still are the desktop's,
// and so are all the values of Signature and Clean.
//
// Each theme also gets a `material` object with the flat colours its controls and
// surfaces are made of (RECIPES); the style sets are composed from them in
// mobile/src/theme/unistyles.ts.
//
// Colours outside sRGB: a browser clips each channel, which is what the desktop's
// Signature and Clean look like on screen, so those themes are clipped too. Clay's
// are gamut-mapped (same hue, less chroma).
//
// The script lives in mobile/ so `culori` resolves from mobile/node_modules
// and the root lockfile stays untouched.
import { readFileSync, writeFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import {
  clampRgb,
  converter,
  formatHex,
  formatHex8,
  interpolateWithPremultipliedAlpha,
  parse,
  toGamut,
  wcagContrast,
} from 'culori'

const GLOBALS_CSS = new URL('../../src/styles/globals.css', import.meta.url)
const TAILWIND_THEME_CSS = new URL('../../node_modules/tailwindcss/theme.css', import.meta.url)
const OUT = new URL('../src/theme/tokens.generated.json', import.meta.url)
const check = process.argv.includes('--check')

/** Token blocks the export reads. `.rad-*` forms of these are added below. */
const TOKEN_SELECTORS = [
  '@theme',
  ':root',
  '.dark',
  '.dark.surface-soft',
  '.dark.surface-lumen',
  ':root.ds-clean',
  ':root.dark.ds-clean',
  ':root.ds-clay',
  ':root.dark.ds-clay',
]
const RADIUS_VARIANTS = ['medium', 'high']

/** The 8 themes: the classes `src/lib/designSystem.ts` stamps on <html>. */
const THEMES = {
  signatureLight: ['ds-signature'],
  signatureDark: ['ds-signature', 'dark'],
  signatureDarkSoft: ['ds-signature', 'dark', 'surface-soft'],
  signatureDarkLumen: ['ds-signature', 'dark', 'surface-lumen'],
  cleanLight: ['ds-clean'],
  cleanDark: ['ds-clean', 'dark'],
  clayLight: ['ds-clay'],
  clayDark: ['ds-clay', 'dark'],
}

/** Corner radius levels (designSystem.ts CornerRadius): low stamps no class. */
const CORNER_RADII = { low: null, medium: 'rad-medium', high: 'rad-high' }

const RADII = {
  xs: '--radius-xs',
  sm: '--radius-sm',
  md: '--radius-md',
  lg: '--radius-lg',
  xl: '--radius-xl',
  '2xl': '--radius-2xl',
  button: '--button-radius',
}
const ELEVATION = { 1: '--elev-1', 2: '--elev-2', 3: '--elev-3', 4: '--elev-4' }
const FONTS = {
  sans: '--font-sans',
  display: '--font-display',
  title: '--font-title',
  mono: '--font-mono',
}

/** The bright hues of Clay: under a white symbol, and a journal's colour when it has none of its own. */
const CLAY_HUES = {
  '--hue-grape': '#8b5cf6',
  '--hue-mint': '#10a56f',
  '--hue-pink': '#ec4899',
  '--hue-sky': '#3b82f6',
  '--hue-sunflower': '#cc8500',
  '--hue-coral': '#f2545b',
  // An icon squircle's yellow, which takes a dark symbol: under a white one it has to go down to
  // the brown of `--hue-sunflower`.
  '--disc-sunflower': '#f5b301',
  '--disc-ink-dark': '#1d1a3b',
  '--color-viz-1': 'var(--hue-sunflower)',
  '--color-viz-2': 'var(--hue-grape)',
  '--color-viz-3': 'var(--hue-coral)',
  '--color-viz-4': 'var(--hue-mint)',
  '--color-viz-5': 'var(--hue-pink)',
  '--color-viz-6': 'var(--hue-sky)',
  '--color-success': 'var(--hue-mint)',
  '--color-warning': 'var(--hue-sunflower)',
  '--color-danger': 'var(--hue-coral)',
}

/**
 * Clay on mobile: milky lilac, white cards in soft violet shadows, a vivid indigo.
 * Set over the desktop's values before anything resolves, so the recipe and the
 * WCAG pairs below see these. Every colour the app reads is here; a token that is
 * not keeps the desktop's Clay value and must not be drawn.
 */
const CLAY_PALETTE = {
  light: {
    ...CLAY_HUES,
    '--color-app': '#f3f1ff',
    '--color-panel-1': '#f3f1ff',
    '--color-panel-2': '#f8f7ff',
    '--color-panel-3': '#ffffff',
    '--color-elevated': '#ffffff',
    '--color-selected-tab': '#ffffff',
    '--color-chrome': '#f3f1ff',
    '--color-surface-hi': '#ffffff',
    '--color-surface-subtle': '#f8f7ff',
    '--color-surface-row-hover': '#f5f3ff',
    '--color-surface-control': '#eeecfb',
    '--color-surface-control-hover': '#e6e3f8',
    '--paper': '#ffffff',
    // A bottom sheet is the page again, so that the white groups in it are cards; and what dims
    // the screen behind it.
    '--sheet': 'var(--color-panel-1)',
    '--scrim': 'rgb(29 26 59 / 0.4)',
    '--color-fg': '#1d1a3b',
    '--color-fg-secondary': '#57537a',
    '--color-fg-muted': '#6b6790',
    '--color-fg-inverse': '#ffffff',
    '--color-border-subtle': 'rgb(76 70 170 / 0.08)',
    '--color-border-default': 'rgb(76 70 170 / 0.14)',
    '--color-border-card': 'rgb(76 70 170 / 0.1)',
    '--color-border-strong': 'rgb(76 70 170 / 0.28)',
    // The accent: the primary slab, its lip and its ink; then text, washes, focus.
    '--cta-face': '#5b5bf0',
    '--cta-lip': '#3d3dc2',
    '--cta-ink': '#ffffff',
    '--color-accent': 'var(--cta-face)',
    '--color-accent-fill': 'var(--cta-face)',
    '--color-accent-hover': '#4b4be0',
    '--color-accent-text': '#4646dc',
    '--color-accent-soft': 'rgb(91 91 240 / 0.14)',
    '--color-accent-wash': '#eae8ff',
    '--wash-lip': '#cfcbfa',
    '--toggled': 'var(--color-accent-wash)',
    '--color-focus-ring': 'var(--cta-face)',
    '--color-editor-selection': 'rgb(91 91 240 / 0.28)',
    '--color-editor-highlight': '#ffe58a',
    '--danger-face': '#d9394a',
    '--danger-lip': '#a3222f',
    '--color-danger-text': '#c02a3c',
    '--color-success-text': '#0b7a50',
    '--color-warning-text': '#8a5a00',
    // Fills on a card: a field, a track, a notice, the round buttons.
    '--well': '#eeecfb',
    '--track': '#eeecfb',
    '--raised': '#ffffff',
    '--raised-lip': '#e2dff7',
    '--notice-warning': 'color-mix(in srgb, #f5b301 16%, var(--color-elevated))',
    '--notice-danger': 'color-mix(in srgb, var(--hue-coral) 12%, var(--color-elevated))',
    '--mood': 'color-mix(in srgb, #f5b301 20%, var(--color-elevated))',
    '--star': '#cc8500',
    '--knob': '#ffffff',
    // A switch that is off: deeper than the other tracks, for a white knob to show on it.
    '--toggle-track': '#bbb6e0',
    '--toggle-lip': '#9c96c9',
    '--bar': 'rgb(255 255 255 / 0.86)',
    // Light and shade: never grey, always the accent's violet.
    '--shine': 'rgb(255 255 255 / 0.28)',
    '--press': 'rgb(76 70 170 / 0.14)',
    // What the desktop's `--elev-*` are made of.
    '--neu-hi': 'var(--shine)',
    '--amb': 'var(--shade-button)',
    '--shade-card': 'rgb(76 70 170 / 0.11)',
    '--shade-near': 'rgb(76 70 170 / 0.06)',
    '--shade-button': 'rgb(76 70 170 / 0.14)',
    '--shade-bar': 'rgb(76 70 170 / 0.18)',
    '--glow': 'rgb(91 91 240 / 0.38)',
    '--glow-danger': 'rgb(217 57 74 / 0.28)',
  },
  dark: {
    ...CLAY_HUES,
    '--color-app': '#121127',
    '--color-panel-1': '#121127',
    '--color-panel-2': '#17152f',
    '--color-panel-3': '#1f1d42',
    '--color-elevated': '#1f1d42',
    '--color-selected-tab': '#1f1d42',
    '--color-chrome': '#121127',
    '--color-surface-hi': '#27254f',
    '--color-surface-subtle': '#17152f',
    '--color-surface-row-hover': '#27254f',
    '--color-surface-control': '#262452',
    '--color-surface-control-hover': '#2f2c61',
    '--paper': '#17152f',
    // One step above the page, over a darker scrim: page on page would have no edge.
    '--sheet': '#17152f',
    '--scrim': 'rgb(3 2 12 / 0.72)',
    '--color-fg': '#f4f2ff',
    '--color-fg-secondary': '#bfbbe2',
    '--color-fg-muted': '#9a96c2',
    '--color-fg-inverse': '#ffffff',
    '--color-border-subtle': 'rgb(194 192 255 / 0.1)',
    '--color-border-default': 'rgb(194 192 255 / 0.16)',
    '--color-border-card': 'rgb(194 192 255 / 0.12)',
    '--color-border-strong': 'rgb(194 192 255 / 0.3)',
    '--cta-face': '#6363f2',
    '--cta-lip': '#4040be',
    '--cta-ink': '#ffffff',
    '--color-accent': 'var(--cta-face)',
    '--color-accent-fill': 'var(--cta-face)',
    '--color-accent-hover': '#7776f7',
    '--color-accent-text': '#c2c0ff',
    '--color-accent-soft': 'rgb(120 118 255 / 0.28)',
    '--color-accent-wash': '#2e2b68',
    '--wash-lip': '#1c1a49',
    // Stronger than the wash, which is close to the keys beside it.
    '--toggled': '#3d3a8f',
    '--color-focus-ring': '#8f8dff',
    '--color-editor-selection': 'rgb(120 118 255 / 0.4)',
    '--color-editor-highlight': '#6b5310',
    '--danger-face': '#d9394a',
    '--danger-lip': '#8f1f2c',
    '--color-danger-text': '#ff9aa4',
    '--color-success-text': '#5fd6a4',
    '--color-warning-text': '#ffcf6b',
    '--well': '#161533',
    '--track': '#161533',
    '--raised': '#27254f',
    '--raised-lip': '#1a1838',
    // Violet with a warm cast: amber mixed into the indigo card turns brown.
    '--notice-warning': '#3a3266',
    '--notice-danger': 'color-mix(in srgb, var(--hue-coral) 18%, var(--color-elevated))',
    '--mood': 'color-mix(in srgb, #f5b301 20%, var(--color-elevated))',
    '--star': '#f5b301',
    '--knob': '#d9d7f2',
    '--toggle-track': '#45427a',
    '--toggle-lip': '#2d2a5a',
    '--bar': 'rgb(38 36 82 / 0.9)',
    '--shine': 'rgb(255 255 255 / 0.25)',
    '--press': 'rgb(0 0 0 / 0.28)',
    '--neu-hi': 'var(--shine)',
    '--amb': 'var(--shade-button)',
    '--shade-card': 'rgb(0 0 0 / 0.36)',
    '--shade-near': 'rgb(0 0 0 / 0.12)',
    '--shade-button': 'rgb(0 0 0 / 0.35)',
    '--shade-bar': 'rgb(0 0 0 / 0.5)',
    '--glow': 'rgb(99 99 242 / 0.5)',
    '--glow-danger': 'rgb(217 57 74 / 0.36)',
  },
}

/**
 * What a skin's controls and surfaces are made of, as flat colours: Clay's from
 * CLAY_PALETTE, the others' from their rules in globals.css; mobile/src/theme/unistyles.ts
 * composes the style sets from them. These keys every skin has (the WCAG pairs below use them):
 *
 * `page` is a screen's background, `card` a group's, `paper` the one an entry is
 * written on, `rowPressed` a row under the finger. `secondary` is the plain
 * button, `raised` the round buttons and the chips. `track`, `thumb` and
 * `thumbInk` are the segmented control's, `well` a field's, `star` the favourite's.
 */
const CLAY_RECIPE = {
  page: 'var(--color-panel-1)',
  card: 'var(--color-elevated)',
  paper: 'var(--paper)',
  rowPressed: 'var(--color-surface-row-hover)',
  ctaFace: 'var(--cta-face)',
  ctaInk: 'var(--cta-ink)',
  dangerFace: 'var(--danger-face)',
  dangerInk: 'var(--cta-ink)',
  secondary: 'var(--color-accent-wash)',
  secondaryInk: 'var(--color-accent-text)',
  raised: 'var(--raised)',
  raisedInk: 'var(--color-fg)',
  well: 'var(--well)',
  track: 'var(--track)',
  thumb: 'var(--cta-face)',
  thumbInk: 'var(--cta-ink)',
  star: 'var(--star)',
  accentWash: 'var(--color-accent-wash)',
  // Clay's own: the lips under its slabs, tinted fills, its light and its shadows.
  ctaLip: 'var(--cta-lip)',
  dangerLip: 'var(--danger-lip)',
  washLip: 'var(--wash-lip)',
  raisedLip: 'var(--raised-lip)',
  toggled: 'var(--toggled)',
  noticeWarning: 'var(--notice-warning)',
  noticeDanger: 'var(--notice-danger)',
  mood: 'var(--mood)',
  knob: 'var(--knob)',
  toggleTrack: 'var(--toggle-track)',
  toggleLip: 'var(--toggle-lip)',
  sheet: 'var(--sheet)',
  scrim: 'var(--scrim)',
  bar: 'var(--bar)',
  shine: 'var(--shine)',
  press: 'var(--press)',
  shadeCard: 'var(--shade-card)',
  shadeNear: 'var(--shade-near)',
  shadeButton: 'var(--shade-button)',
  shadeBar: 'var(--shade-bar)',
  glow: 'var(--glow)',
  glowDanger: 'var(--glow-danger)',
  // Its icon squircles: a white symbol on a full hue, a dark one on what is too light for that.
  discInk: 'var(--cta-ink)',
  discInkDark: 'var(--disc-ink-dark)',
  hueGrape: 'var(--hue-grape)',
  hueMint: 'var(--hue-mint)',
  huePink: 'var(--hue-pink)',
  hueSky: 'var(--hue-sky)',
  hueSunflower: 'var(--disc-sunflower)',
  hueCoral: 'var(--hue-coral)',
}

/** What Signature and Clean share: flat controls with a line inside their edge. */
const FLAT_RECIPE = {
  ctaFace: 'var(--color-accent-fill)',
  ctaInk: 'var(--color-fg-inverse)',
  secondaryInk: 'var(--color-fg)',
  raisedInk: 'var(--color-fg)',
  thumbInk: 'var(--color-fg)',
  // A selected chip's line (`RadioOptionPill`).
  selectedRing: 'color-mix(in srgb, var(--color-accent) 40%, transparent)',
}

/**
 * Signature: cards on a tinted canvas. Light, the canvas is the grey of the
 * desktop's side panels and an entry is written on the white main panel; dark,
 * the cards are the lifted charcoal of its entry list.
 */
const SIGNATURE_RECIPE = {
  ...FLAT_RECIPE,
  paper: 'var(--color-elevated)',
  rowPressed: 'var(--color-surface-control)',
  secondary: 'var(--color-surface-control)',
  thumb: 'var(--color-elevated)',
  // The desktop's outlined destructive button.
  dangerFace: 'transparent',
  dangerInk: 'var(--color-danger-text)',
  dangerRing: 'color-mix(in srgb, var(--color-danger) 40%, transparent)',
}

/** Clean: one surface, outlines, one solid accent fill. */
const CLEAN_RECIPE = {
  ...FLAT_RECIPE,
  page: 'var(--color-panel-1)',
  card: 'var(--color-panel-1)',
  paper: 'var(--color-panel-1)',
  rowPressed: 'var(--color-surface-row-hover)',
  secondary: 'var(--color-panel-1)',
  raised: 'var(--color-panel-1)',
  well: 'var(--color-panel-1)',
  dangerFace: 'var(--color-danger-fill)',
  dangerInk: 'var(--color-fg-inverse)',
}

/** The favourite star, darkened where the desktop's amber is under 3:1 on a light button. */
const DARK_STAR = 'oklch(from var(--color-emotion-neutral) 0.62 c h)'

const RECIPES = {
  signature: {
    light: {
      ...SIGNATURE_RECIPE,
      page: 'var(--color-selected-tab)',
      card: 'var(--color-elevated)',
      raised: 'var(--color-elevated)',
      well: 'var(--color-surface-control)',
      track: 'var(--color-selected-tab)',
      star: DARK_STAR,
      controlRing: 'var(--color-border-default)',
      pressShade: 'rgb(0 0 0 / 0.1)',
    },
    dark: {
      ...SIGNATURE_RECIPE,
      page: 'var(--color-elevated)',
      card: 'var(--color-selected-tab)',
      raised: 'var(--color-selected-tab)',
      // The desktop's field colour; on the control surface a red notice is under 4.5:1.
      well: 'var(--color-elevated)',
      track: 'var(--color-surface-subtle)',
      star: 'var(--color-emotion-neutral)',
      controlRing: 'var(--color-border-strong)',
      pressShade: 'rgb(0 0 0 / 0.22)',
    },
  },
  clean: {
    light: {
      ...CLEAN_RECIPE,
      track: 'var(--color-panel-1)',
      thumb: 'var(--color-surface-control)',
      star: DARK_STAR,
      controlRing: 'var(--color-border-strong)',
      pressShade: 'rgb(0 0 0 / 0.1)',
    },
    dark: {
      ...CLEAN_RECIPE,
      track: 'var(--color-surface-subtle)',
      thumb: 'var(--color-panel-1)',
      star: 'var(--color-emotion-neutral)',
      controlRing: 'var(--color-border-strong)',
      pressShade: 'rgb(0 0 0 / 0.22)',
    },
  },
  clay: { light: CLAY_RECIPE, dark: CLAY_RECIPE },
}

/** Themes that are exported for later and drawn nowhere: only the base pairs are checked. */
const NOT_SHIPPED = ['signatureDarkSoft', 'signatureDarkLumen']

/** WCAG AA pairs (foreground on background), checked on every theme. `m.*` is the recipe. */
const WCAG_MIN = 4.5
const WCAG_PAIRS = [
  ['fg', 'panel1'],
  ['fg', 'panel2'],
  ['fg', 'elevated'],
  ['fgSecondary', 'panel1'],
  ['fgSecondary', 'panel2'],
  ['fgSecondary', 'elevated'],
  ['fgInverse', 'accent'],
]

/** Label pairs of the shipped themes. A translucent background lies on the last colour. */
const SHIPPED_PAIRS = [
  ...['m.page', 'm.card', 'm.paper'].flatMap((bg) => [
    ['fg', bg],
    ['fgSecondary', bg],
    ['fgMuted', bg],
    ['accentText', bg],
    ['dangerText', bg],
  ]),
  // A match in a search result.
  ['accentText', 'accentSoft', 'm.card'],
  ['fg', 'm.rowPressed'],
  ['fgSecondary', 'm.rowPressed'],
  ['m.ctaInk', 'm.ctaFace'],
  ['fgInverse', 'accentFill'],
  ['m.dangerInk', 'm.dangerFace', 'm.page'],
  ['m.dangerInk', 'm.dangerFace', 'm.card'],
  ['m.secondaryInk', 'm.secondary'],
  ['m.raisedInk', 'm.raised'],
  // `caution`'s label, the selected tab's.
  ['fg', 'm.secondary'],
  // Text, placeholders and notices in the wells.
  ['fg', 'm.well'],
  ['fgMuted', 'm.well'],
  ['warningText', 'm.well'],
  ['dangerText', 'm.well'],
  ['fgSecondary', 'm.track'],
  ['m.thumbInk', 'm.thumb'],
]
const CLAY_PAIRS = [
  // The plain button, a selected chip or tab, a flat button while it is pressed.
  ['accentText', 'm.accentWash'],
  // A format key that is on.
  ['accentText', 'm.toggled'],
  ['fgMuted', 'm.track'],
  // The tab bar's own labels, over what scrolls under it.
  ['fgMuted', 'm.bar', 'm.page'],
  ['fgMuted', 'm.bar', 'm.card'],
  ['warningText', 'm.noticeWarning'],
  ['dangerText', 'm.noticeDanger'],
  // The plain button on the page itself is a raised one.
  ['accentText', 'm.raised'],
  // What stands on a sheet beside its cards: its title row, an explanation, a flat button.
  ['fg', 'm.sheet'],
  ['fgSecondary', 'm.sheet'],
  ['fgMuted', 'm.sheet'],
  ['accentText', 'm.sheet'],
]
/** A flat button while it is pressed, a selected chip or tab, a skin's tile. */
const FLAT_PAIRS = [
  ['accentText', 'surfaceControl'],
  ['accentText', 'm.accentWash'],
  ['fgSecondary', 'surfaceControl'],
]
/** Both ends of Signature's gradient, under the primary button's label. */
const SIGNATURE_PAIRS = [
  ['m.ctaInk', 'm.ctaStart'],
  ['m.ctaInk', 'm.ctaEnd'],
]

/** Symbols need 3:1 (WCAG 1.4.11). */
const SYMBOL_MIN = 3
const SYMBOL_PAIRS = [
  ['dangerText', 'm.secondary'],
  ['accentText', 'm.secondary'],
  // The favourite star, on its button and in a list row.
  ['m.star', 'm.raised'],
  ['m.star', 'm.card'],
]
const CLAY_SYMBOL_PAIRS = [
  // The symbol on each of Clay's squircles.
  ...[
    'm.ctaFace',
    'm.dangerFace',
    'm.hueGrape',
    'm.hueMint',
    'm.huePink',
    'm.hueSky',
    'm.hueCoral',
  ].map((fill) => ['m.discInk', fill]),
  ['m.discInkDark', 'm.hueSunflower'],
  // A selected chip is known by its fill: beside the others, and on what it stands on.
  ['m.ctaFace', 'm.raised'],
  ['m.ctaFace', 'm.card'],
  ['m.ctaFace', 'm.page'],
  ['m.ctaFace', 'm.sheet'],
]
/** A switch's knob while it is off. */
const FLAT_SYMBOL_PAIRS = [['fgMuted', 'surfaceHi']]

/**
 * How strong a hue is under what stands on it, over the page or a card: the symbol in
 * Signature's icon discs, a journal's name on its colour. `DISC_TINT` in
 * mobile/src/theme/unistyles.ts has the same two values.
 */
const DISC_TINT = { light: 0.16, dark: 0.22 }
const JOURNAL_HUES = ['viz1', 'viz2', 'viz3', 'viz4', 'viz5', 'viz6']
const DISC_HUES = [
  ...JOURNAL_HUES,
  'accentText',
  'dangerText',
  'successText',
  'warningText',
]

/**
 * Mobile-only overrides of Signature and Clean, applied after the desktop values
 * resolve. An entry here exists only because the desktop value fails a WCAG pair
 * above (or, once, cannot be seen), and is recorded in docs/LATER.md.
 * The value is another token of the same theme.
 *
 * `accent` (Signature and Clean): in the dark themes the chrome accent is art-directed light
 * (globals.css, comment on `--color-accent-fill`: it "only clears ~2.3–3.6:1
 * against white — fine for icons and short chrome, not for wrapped
 * paragraphs"). The desktop puts button labels on `--color-accent-fill`;
 * mobile paints `accent` under labels, so it takes the fill. Links use
 * `accentText`, never `accent`. The light ones fail by less (4.34:1, as a browser
 * shows them) and take it too.
 *
 * `borderSubtle` (Signature dark): the token is one step off the card (#2a2a2a on
 * #292929), so the lines between mobile's rows would not show.
 */
const MOBILE_OVERRIDES = {
  signatureLight: { accent: '--color-accent-fill' },
  signatureDark: { accent: '--color-accent-fill', borderSubtle: '--color-border-default' },
  signatureDarkSoft: { accent: '--color-accent-fill' },
  signatureDarkLumen: { accent: '--color-accent-fill' },
  cleanLight: { accent: '--color-accent-fill' },
  cleanDark: { accent: '--color-accent-fill' },
}

// ── CSS parsing ─────────────────────────────────────────────────────────────

function stripComments(css) {
  return css.replace(/\/\*[\s\S]*?\*\//g, '')
}

/** Top-level rules `{ prelude, body }`, recursing into at-rule bodies. */
function parseRules(css, nested = false, out = []) {
  let i = 0
  while (i < css.length) {
    const open = css.indexOf('{', i)
    if (open < 0) break
    // A statement before the block (`@import …;`) ends at its `;`.
    let start = i
    const semi = css.lastIndexOf(';', open)
    if (semi >= start) start = semi + 1
    const prelude = css.slice(start, open).trim()
    let depth = 0
    let close = open
    for (; close < css.length; close++) {
      if (css[close] === '{') depth++
      else if (css[close] === '}' && --depth === 0) break
    }
    if (depth !== 0) throw new Error(`unbalanced braces after "${prelude}"`)
    const body = css.slice(open + 1, close)
    const isAtRule = prelude.startsWith('@') && !/^@theme\b/.test(prelude)
    if (isAtRule) parseRules(body, true, out)
    else out.push({ prelude: prelude.replace(/\s+/g, ' '), body, nested })
    i = close + 1
  }
  return out
}

/** `--name: value` declarations of a block, split on `;` outside parentheses. */
function declarations(body) {
  const decls = []
  let depth = 0
  let current = ''
  for (const ch of `${body};`) {
    if (ch === '(') depth++
    if (ch === ')') depth--
    if (ch === ';' && depth === 0) {
      const colon = current.indexOf(':')
      const name = current.slice(0, colon).trim()
      if (colon > 0 && name.startsWith('--')) {
        decls.push([name, current.slice(colon + 1).trim().replace(/\s+/g, ' ')])
      }
      current = ''
    } else current += ch
  }
  return decls
}

/** Selector → { classes, specificity }, or null when it is not a token block. */
function tokenSelector(selector) {
  if (selector === '@theme') return { classes: [], layer: 1, specificity: 0 }
  const variant = selector.match(/^(.*)\.rad-(medium|high)$/)
  const stem = variant ? variant[1] : selector
  if (!(TOKEN_SELECTORS.includes(stem) || (variant && ['', ':root'].includes(stem)))) return null
  const classes = selector.split('.').slice(1)
  const root = selector.startsWith(':root') ? 1 : 0
  return { classes, layer: 2, specificity: root + classes.length }
}

/** Every token declaration with its cascade weight. */
function collectDeclarations() {
  const decls = []
  let order = 0
  // Tailwind's own defaults: lowest layer, first `@theme default` block only.
  const tailwind = parseRules(stripComments(readFileSync(TAILWIND_THEME_CSS, 'utf8')))
  const defaults = tailwind.find((r) => r.prelude === '@theme default')
  if (!defaults) throw new Error('tailwindcss/theme.css: no `@theme default` block')
  for (const [name, value] of declarations(defaults.body)) {
    decls.push({ name, value, classes: [], layer: 0, specificity: 0, order: order++ })
  }

  for (const rule of parseRules(stripComments(readFileSync(GLOBALS_CSS, 'utf8')))) {
    for (const selector of splitTopLevel(rule.prelude, ',')) {
      const token = tokenSelector(selector)
      if (!token) continue
      if (rule.nested) {
        throw new Error(`globals.css: token block "${selector}" inside an at-rule is not supported`)
      }
      if (rule.body.includes('{')) {
        throw new Error(`globals.css: token block "${selector}" has nested rules (not supported)`)
      }
      for (const [name, value] of declarations(rule.body)) {
        decls.push({ name, value, ...token, order: order++ })
      }
    }
  }
  return decls
}

/** The winning declaration per property for an <html> class set. */
function cascade(decls, classes) {
  const winners = new Map()
  for (const d of decls) {
    if (!d.classes.every((c) => classes.includes(c))) continue
    const prev = winners.get(d.name)
    const beats =
      !prev ||
      d.layer > prev.layer ||
      (d.layer === prev.layer && d.specificity > prev.specificity) ||
      (d.layer === prev.layer && d.specificity === prev.specificity && d.order > prev.order)
    if (beats) winners.set(d.name, d)
  }
  return new Map([...winners].map(([name, d]) => [name, d.value]))
}

/** Value of `name` with every var() resolved; throws on a missing property. */
function resolve(props, name, theme, chain = []) {
  if (chain.includes(name)) throw new Error(`${theme}: var() cycle ${[...chain, name].join(' → ')}`)
  const value = props.get(name)
  if (value === undefined) {
    const via = chain.length ? ` (via ${chain.join(' → ')})` : ''
    throw new Error(`${theme}: custom property ${name} is not defined${via}`)
  }
  return resolveValue(props, value, theme, [...chain, name])
}

/** `value` with every var() resolved. */
function resolveValue(props, value, theme, chain = []) {
  return substituteVars(value, (ref, fallback) => {
    if (!props.has(ref) && fallback !== undefined) return fallback
    return resolve(props, ref, theme, chain)
  })
}

function substituteVars(value, lookup) {
  let out = ''
  let i = 0
  while (i < value.length) {
    const at = value.indexOf('var(', i)
    if (at < 0) return out + value.slice(i)
    out += value.slice(i, at)
    let depth = 0
    let end = at + 3
    for (; end < value.length; end++) {
      if (value[end] === '(') depth++
      else if (value[end] === ')' && --depth === 0) break
    }
    const [ref, fallback] = splitTopLevel(value.slice(at + 4, end), ',', 2)
    out += lookup(ref.trim(), fallback?.trim())
    i = end + 1
  }
  return out
}

/** Split on `sep` outside parentheses (at most `limit` parts). */
function splitTopLevel(text, sep, limit = Infinity) {
  const parts = []
  let depth = 0
  let current = ''
  for (const ch of text) {
    if (ch === '(') depth++
    if (ch === ')') depth--
    if (ch === sep && depth === 0 && parts.length < limit - 1) {
      parts.push(current)
      current = ''
    } else current += ch
  }
  parts.push(current)
  return parts.map((p) => p.trim())
}

// ── Values ──────────────────────────────────────────────────────────────────

const toRgb = toGamut('rgb')
const convertRgb = converter('rgb')
const toOklch = converter('oklch')
const MIX_SPACES = { oklab: 'oklab', srgb: 'rgb' }

/** Whether the theme being exported clips colours outside sRGB, as a browser does, or maps them. */
let clips = false

/** CSS colour → `#rrggbb` (opaque) or `#rrggbbaa`, in sRGB. */
function hex(css, where) {
  const color = parseColor(css, where)
  const rgb = clips ? clampRgb(convertRgb(color)) : toRgb(color)
  return (rgb.alpha ?? 1) < 1 ? formatHex8(rgb) : formatHex(rgb)
}

function parseColor(css, where) {
  // The one relative form globals.css uses: another lightness, same chroma and hue.
  const relative = css.match(/^oklch\(\s*from (.+) (\d*\.?\d+) c h\)$/)
  if (relative) return { ...toOklch(parseColor(relative[1], where)), l: +relative[2] }
  const mix = css.match(/^color-mix\(\s*in (oklab|srgb)\s*,(.*)\)$/)
  if (mix) {
    const [a, b] = splitTopLevel(mix[2], ',').map((part) => {
      const pct = part.match(/\s+(\d+(?:\.\d+)?)%$/)
      return { color: parseColor(pct ? part.slice(0, pct.index) : part, where), pct: pct && +pct[1] }
    })
    const pa = a.pct ?? (b.pct === null ? 50 : 100 - b.pct)
    const pb = b.pct ?? 100 - pa
    if (pa + pb !== 100) throw new Error(`${where}: color-mix percentages must sum to 100: ${css}`)
    return interpolateWithPremultipliedAlpha([a.color, b.color], MIX_SPACES[mix[1]])(pb / 100)
  }
  const color = parse(css)
  if (!color) throw new Error(`${where}: cannot parse colour "${css}"`)
  return color
}

/** CSS length → px number (16px root, rounded to 2 decimals). */
function px(css, where) {
  const m = css.match(/^(-?\d*\.?\d+)(px|rem)?$/)
  if (!m || (m[2] === undefined && +m[1] !== 0)) throw new Error(`${where}: unsupported length "${css}"`)
  return Math.round(+m[1] * (m[2] === 'rem' ? 16 : 1) * 100) / 100
}

/** box-shadow → RN `boxShadow` array (`none` → []). */
function shadow(css, where) {
  if (css === 'none') return []
  return splitTopLevel(css, ',').map((layer) => {
    const parts = splitTopLevel(layer, ' ').filter(Boolean)
    const inset = parts[0] === 'inset'
    if (inset) parts.shift()
    const lengths = []
    while (parts.length > 1 && /^-?\d*\.?\d+(px|rem)?$/.test(parts[0])) lengths.push(parts.shift())
    if (parts.length !== 1 || lengths.length < 2 || lengths.length > 4) {
      throw new Error(`${where}: unsupported shadow layer "${layer}"`)
    }
    const [offsetX, offsetY, blurRadius = 0, spreadDistance = 0] = lengths.map((l) => px(l, where))
    return { offsetX, offsetY, blurRadius, spreadDistance, color: hex(parts[0], where), inset }
  })
}

/** A two-stop linear-gradient → its angle and its colours. */
function gradient(css, where) {
  const parts = css.match(/^linear-gradient\((\d+)deg,(.*)\)$/)
  const stops = parts && splitTopLevel(parts[2], ',')
  if (stops?.length !== 2) throw new Error(`${where}: unsupported gradient "${css}"`)
  return { ctaAngle: +parts[1], ctaStart: hex(stops[0], where), ctaEnd: hex(stops[1], where) }
}

/** font-family list → family names, quotes removed. */
function fontStack(css) {
  return splitTopLevel(css, ',').map((f) => f.replace(/^['"]|['"]$/g, ''))
}

function camel(name) {
  return name.replace(/-([a-z0-9])/g, (_, c) => c.toUpperCase())
}

// ── Export ──────────────────────────────────────────────────────────────────

const decls = collectDeclarations()

// The colour set is what globals.css registers in `@theme` (every theme has it).
const colorNames = [
  ...new Set(decls.filter((d) => d.layer === 1 && d.name.startsWith('--color-')).map((d) => d.name)),
]

const themes = {}
const wcagRows = []
let failed = false

for (const [theme, classes] of Object.entries(THEMES)) {
  const props = cascade(decls, classes)
  const skin = classes[0].slice('ds-'.length)
  const mode = classes.includes('dark') ? 'dark' : 'light'
  clips = skin !== 'clay'
  if (skin === 'clay') {
    for (const [name, css] of Object.entries(CLAY_PALETTE[mode])) props.set(name, css)
  }
  const value = (name) => resolve(props, name, theme)

  const colors = {}
  for (const name of colorNames) colors[camel(name.slice('--color-'.length))] = hex(value(name), `${theme} ${name}`)
  const desktop = { ...colors }

  const overrides = MOBILE_OVERRIDES[theme] ?? {}
  for (const [key, source] of Object.entries(overrides)) {
    if (!(key in colors)) throw new Error(`${theme}: override of unknown colour "${key}"`)
    colors[key] = hex(value(source), `${theme} ${source}`)
  }

  const material = {}
  for (const [key, css] of Object.entries(RECIPES[skin][mode])) {
    material[key] = hex(resolveValue(props, css, theme), `${theme} material.${key}`)
  }
  // Clay has its own; here it is `accentSoft` on a card, opaque so that it looks the same anywhere.
  material.accentWash ??= over(colors.accentSoft, material.card)
  if (skin === 'signature') {
    Object.assign(material, gradient(value('--grad-accent-fill'), `${theme} --grad-accent-fill`))
    material.glow = shadow(value('--shadow-primary-glow'), `${theme} --shadow-primary-glow`)
  }
  for (const [key, color] of Object.entries(material)) desktop[`m.${key}`] = color

  const mobile = { ...desktop, ...colors }
  const labels = (pairs) => pairs.map(([fg, bg, under]) => ({ fg, bg, under, min: WCAG_MIN }))
  const symbols = (pairs) => pairs.map(([fg, bg, under]) => ({ fg, bg, under, min: SYMBOL_MIN }))
  const pairs = labels(WCAG_PAIRS)
  if (!NOT_SHIPPED.includes(theme)) {
    pairs.push(
      ...labels(SHIPPED_PAIRS),
      ...labels(skin === 'clay' ? CLAY_PAIRS : FLAT_PAIRS),
      ...labels(skin === 'signature' ? SIGNATURE_PAIRS : []),
      ...symbols(SYMBOL_PAIRS),
      ...symbols(skin === 'clay' ? CLAY_SYMBOL_PAIRS : FLAT_SYMBOL_PAIRS),
    )
    const alpha = Math.round(DISC_TINT[mode] * 255).toString(16)
    for (const hue of DISC_HUES) desktop[`disc.${hue}`] = mobile[`disc.${hue}`] = mobile[hue] + alpha
    const onTint = (fg, hue) => [[fg, `disc.${hue}`, 'm.page'], [fg, `disc.${hue}`, 'm.card']]
    // Clean's symbols stand on no disc, in `fgSecondary`; Clay's on a full hue.
    if (skin === 'signature') pairs.push(...DISC_HUES.flatMap((hue) => symbols(onTint(hue, hue))))
    // A journal's name on its colour is mixed toward `fg` until it passes (`journalChip` in
    // src/lib/journalColors.ts, whose test has the names themselves): `fg` must pass.
    pairs.push(...JOURNAL_HUES.flatMap((hue) => labels(onTint('fg', hue))))
  }
  for (const { fg, bg, under, min } of pairs) {
    const contrast = (set) =>
      wcagContrast(opaque(set[fg], theme, fg), opaque(over(set[bg], set[under]), theme, bg))
    const [desktopRatio, ratio] = [contrast(desktop), contrast(mobile)]
    const overridden = desktop[fg] !== mobile[fg] || desktop[bg] !== mobile[bg]
    let status = ratio >= min ? 'ok' : 'FAIL'
    if (overridden && desktopRatio >= min) status = 'STALE OVERRIDE'
    if (status !== 'ok') failed = true
    if (status === 'ok' && min !== WCAG_MIN) status = `ok (symbol, ${min}:1)`
    const pair = `${fg} on ${bg}${under ? ` over ${under}` : ''}`
    wcagRows.push({ theme, pair, desktopRatio, ratio, overridden, status })
  }

  const radii = {}
  for (const [level, variantClass] of Object.entries(CORNER_RADII)) {
    const variantProps = cascade(decls, variantClass ? [...classes, variantClass] : classes)
    radii[level] = {}
    for (const [key, name] of Object.entries(RADII)) {
      radii[level][key] = px(resolve(variantProps, name, `${theme}.${level}`), `${theme} ${name}`)
    }
  }

  const elevation = {}
  for (const [key, name] of Object.entries(ELEVATION)) elevation[key] = shadow(value(name), `${theme} ${name}`)

  const fonts = {}
  for (const [key, name] of Object.entries(FONTS)) fonts[key] = fontStack(value(name))

  themes[theme] = { colors, material, radii, elevation, fonts }
}

/** A translucent colour laid on an opaque one. */
function over(color, under) {
  if (color.length === 7 || under === undefined) return color
  const [top, bottom] = [parse(color), parse(under)]
  const mix = (channel) => top[channel] * top.alpha + bottom[channel] * (1 - top.alpha)
  return formatHex({ mode: 'rgb', r: mix('r'), g: mix('g'), b: mix('b') })
}

function opaque(color, theme, key) {
  if (color.length !== 7) throw new Error(`${theme}: WCAG pair colour ${key} is not opaque (${color})`)
  return color
}

const json = `${JSON.stringify(
  {
    $comment:
      'Generated by mobile/scripts/export-design-tokens.mjs from src/styles/globals.css and its own Clay palette (`pnpm tokens:export`). Do not edit.',
    mobileOverrides: MOBILE_OVERRIDES,
    themes,
  },
  null,
  2,
)}\n`

printWcag()

const outPath = fileURLToPath(OUT)
if (check) {
  let current = null
  try {
    current = readFileSync(outPath, 'utf8')
  } catch {
    // Missing file is stale.
  }
  if (current !== json) {
    console.error(`${outPath} is stale; run \`pnpm tokens:export\``)
    process.exit(1)
  }
} else {
  writeFileSync(outPath, json)
  console.log(`wrote ${outPath} (${Object.keys(themes).length} themes)`)
}
if (failed) {
  console.error(`WCAG: a declared pair is below its minimum or an override is no longer needed`)
  process.exit(1)
}

function printWcag() {
  const rows = wcagRows.map((r) => [
    r.theme,
    r.pair,
    r.desktopRatio.toFixed(2),
    r.overridden ? r.ratio.toFixed(2) : '',
    r.status,
  ])
  const head = ['theme', 'pair', 'desktop', 'mobile override', 'status']
  const widths = head.map((h, i) => Math.max(h.length, ...rows.map((r) => r[i].length)))
  for (const r of [head, ...rows]) console.log(r.map((c, i) => c.padEnd(widths[i])).join('  '))
}
