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
// `:root.ds-clean`, `:root.dark.ds-clean`, `:root.ds-clay`, `:root.dark.ds-clay`,
// and their `.rad-medium` / `.rad-high` forms). Several blocks share a selector; each
// theme takes them through the real cascade (specificity, then source order),
// with `@theme` as the lowest layer and Tailwind's `@theme default` (the
// radius ladder Signature does not restate) below it. A custom property an
// exported token needs that no block defines is an error.
//
// The phone app is dark only (2026-12-30): one theme per skin.
//
// The colours of the four skins are mobile's own (PALETTES): the desktop's are warm
// paper, greys and outlines, and the phone has four dark looks that separate by fill and
// space (2026-12-30: "night candy", "graphite", "aurora", "pearl on black"). Radii and fonts
// still are the desktop's. Onyx is only the phone's: what is
// not a colour of its palette (radii, fonts) is Signature's, and its type is in
// mobile/src/theme/unistyles.ts.
//
// Each theme also gets a `material` object with the flat colours its controls and
// surfaces are made of (RECIPES); the style sets are composed from them in
// mobile/src/theme/unistyles.ts.
//
// Colours outside sRGB (only the desktop's are): a browser clips each channel, which is
// what the desktop's Signature and Clean look like on screen, so those themes are clipped
// too. Clay's are gamut-mapped (same hue, less chroma).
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
  ':root.ds-clean',
  ':root.dark.ds-clean',
  ':root.ds-clay',
  ':root.dark.ds-clay',
]
const RADIUS_VARIANTS = ['medium', 'high']

/** The themes, named after their skin: the classes `src/lib/designSystem.ts` stamps on <html>. */
const THEMES = {
  signatureDark: ['ds-signature', 'dark'],
  cleanDark: ['ds-clean', 'dark'],
  clayDark: ['ds-clay', 'dark'],
  onyxDark: ['ds-signature', 'dark'],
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
const FONTS = {
  sans: '--font-sans',
  display: '--font-display',
  title: '--font-title',
  mono: '--font-mono',
}

/** Clay's candies: a disc under a dark symbol, and a journal's colour when it has none of its own. */
const CLAY_HUES = {
  '--hue-lilac': '#b4a2ff',
  '--hue-mint': '#6fe3b4',
  '--hue-peach': '#ffb085',
  '--hue-pink': '#ff94c2',
  '--hue-sky': '#7cc4ff',
  '--hue-butter': '#ffd566',
  // The symbol on a journal's own colour, which may be dark; every candy takes the dark one.
  '--disc-ink': '#ffffff',
  '--disc-ink-dark': '#1b1338',
  '--color-viz-1': 'var(--hue-butter)',
  '--color-viz-2': 'var(--hue-lilac)',
  '--color-viz-3': 'var(--hue-peach)',
  '--color-viz-4': 'var(--hue-mint)',
  '--color-viz-5': 'var(--hue-pink)',
  '--color-viz-6': 'var(--hue-sky)',
  '--color-success': 'var(--hue-mint)',
  '--color-warning': 'var(--hue-butter)',
  '--color-danger': 'var(--danger-face)',
}

/**
 * Clay, "night candy": a warm aubergine-black page, pillowy cards on it, and pastel slabs whose
 * labels are dark. Set over the desktop's values before anything resolves, so the recipe and the
 * WCAG pairs below see these. Every colour the app reads is here; a token that is
 * not keeps the desktop's Clay value and must not be drawn.
 */
const CLAY_PALETTE = {
  ...CLAY_HUES,
  '--color-app': '#15121c',
  '--color-panel-1': '#15121c',
  '--color-panel-2': '#1a1623',
  '--color-panel-3': '#211c2c',
  '--color-elevated': '#211c2c',
  '--color-selected-tab': '#211c2c',
  '--color-chrome': '#15121c',
  '--color-surface-hi': '#2d2740',
  '--color-surface-subtle': '#1a1623',
  '--color-surface-row-hover': '#2d2740',
  '--color-surface-control': '#332c48',
  '--color-surface-control-hover': '#3d3556',
  '--paper': '#1a1623',
  // A bottom sheet, one step above the page (page on page would have no edge), and what dims
  // the screen behind it.
  '--sheet': '#1a1623',
  '--scrim': 'rgb(7 5 11 / 0.72)',
  '--color-fg': '#f5f2ff',
  '--color-fg-secondary': '#bdb6d0',
  '--color-fg-muted': '#8f889f',
  '--color-fg-inverse': 'var(--cta-ink)',
  '--color-border-subtle': 'rgb(214 204 255 / 0.08)',
  '--color-border-default': 'rgb(214 204 255 / 0.14)',
  '--color-border-card': 'rgb(214 204 255 / 0.1)',
  '--color-border-strong': 'rgb(214 204 255 / 0.3)',
  // The accent: the primary slab, its lip and its ink; then text, washes, focus.
  '--cta-face': '#b4a2ff',
  '--cta-lip': '#8570e0',
  '--cta-ink': '#1b1338',
  '--color-accent': 'var(--cta-face)',
  '--color-accent-fill': 'var(--cta-face)',
  '--color-accent-hover': '#c4b5ff',
  '--color-accent-text': '#c9bcff',
  '--color-accent-soft': 'rgb(180 162 255 / 0.24)',
  '--color-accent-wash': '#3a3160',
  '--wash-lip': '#272044',
  // Stronger than the wash, which is close to the keys beside it.
  '--toggled': '#4d4083',
  '--color-focus-ring': '#b4a2ff',
  '--color-editor-selection': 'rgb(180 162 255 / 0.36)',
  '--color-editor-highlight': '#6b5310',
  '--danger-face': '#ff7a85',
  '--danger-lip': '#cf4f5f',
  '--danger-ink': '#3a0a14',
  '--color-danger-text': '#ff9aa3',
  '--color-success-text': '#8becc5',
  '--color-warning-text': '#ffdd85',
  // Fills on a card: a field, a track, a notice, the round buttons.
  '--well': '#1a1623',
  '--track': '#1a1623',
  '--raised': '#2d2740',
  '--raised-lip': '#1d182a',
  // Violet with a warm cast: amber mixed into the card turns brown.
  '--notice-warning': '#3b3049',
  '--notice-danger': '#46253a',
  '--mood': '#3b3352',
  '--star': 'var(--hue-butter)',
  '--knob': '#e6e0f7',
  // On the pastel of a switch that is on.
  '--knob-on': '#2a1f52',
  '--toggle-track': '#4c4468',
  '--toggle-lip': '#aba3c4',
  '--bar': '#241f31',
  '--tab-bar': '#2a243b',
  '--tab-ink': '#aaa2bf',
  // The light along a top edge: of a coloured slab or a candy, and of a card.
  '--shine': 'rgb(255 255 255 / 0.45)',
  '--card-hi': 'rgb(255 255 255 / 0.07)',
  '--press': 'rgb(27 19 56 / 0.3)',
}

const CLEAN_HUES = {
  // iOS's own dark hues; the green, the teal and the orange are deeper, to carry a white symbol.
  '--hue-blue': '#0a84ff',
  '--hue-indigo': '#5e5ce6',
  '--hue-teal': '#1391a8',
  '--hue-green': '#1f9d48',
  '--hue-orange': '#e06c00',
  '--hue-pink': '#ff375f',
  '--hue-purple': '#bf5af2',
  '--hue-gray': '#7c7c82',
  '--disc-ink-dark': '#1c1c1e',
  '--color-viz-1': 'var(--hue-orange)',
  '--color-viz-2': 'var(--hue-indigo)',
  '--color-viz-3': 'var(--hue-teal)',
  '--color-viz-4': 'var(--hue-green)',
  '--color-viz-5': 'var(--hue-pink)',
  '--color-viz-6': 'var(--hue-blue)',
  '--color-success': '#30d158',
  '--color-warning': '#ff9f0a',
  '--color-danger': '#ff453a',
}
/**
 * Clean, "graphite": iOS's own dark greys, flat groups on true black, and one blue. Nothing
 * is cast, lit or drawn around. The same tokens as Clay's, less what only a slab has.
 */
const CLEAN_PALETTE = {
  ...CLEAN_HUES,
  '--color-app': '#000000',
  '--color-panel-1': '#000000',
  '--color-panel-2': '#0d0d0e',
  '--color-panel-3': '#1c1c1e',
  '--color-elevated': '#1c1c1e',
  '--color-surface-row-hover': '#2c2c2e',
  // A picture that is not there yet, code: on the page and on a card.
  '--color-surface-control': '#2c2c2e',
  '--paper': '#000000',
  '--sheet': '#0d0d0e',
  '--scrim': 'rgb(0 0 0 / 0.68)',
  '--color-fg': '#ffffff',
  '--color-fg-secondary': '#aeaeb2',
  '--color-fg-muted': '#949499',
  '--color-fg-inverse': '#ffffff',
  '--color-border-default': '#38383a',
  '--color-border-strong': '#545458',
  '--cta-face': '#0073e7',
  '--cta-ink': '#ffffff',
  '--color-accent': 'var(--cta-face)',
  '--color-accent-fill': 'var(--cta-face)',
  '--color-accent-text': '#409cff',
  '--color-accent-soft': 'rgb(10 132 255 / 0.2)',
  '--color-accent-wash': '#10294a',
  '--color-focus-ring': '#0a84ff',
  '--color-editor-selection': 'rgb(10 132 255 / 0.4)',
  '--color-editor-highlight': '#6b5310',
  '--danger-face': '#d92c22',
  '--color-danger-text': '#ff453a',
  '--color-success-text': '#30d158',
  '--color-warning-text': '#ffb340',
  '--well': '#2c2c2e',
  '--track': '#2c2c2e',
  '--raised': '#2c2c2e',
  '--notice-warning': '#33291a',
  '--notice-danger': '#331614',
  '--mood': '#3a3a3c',
  '--star': '#ffd60a',
  '--knob': '#ffffff',
  '--toggle-track': '#48484a',
  '--bar': '#1c1c1e',
  '--press': 'rgb(0 0 0 / 0.25)',
}

const SIGNATURE_HUES = {
  // From the top left to the bottom right of a circle, under a white symbol; the amber takes a dark one.
  '--hue-amber': '#ffc04d',
  '--hue-amber-end': '#ff8a3d',
  '--hue-violet': '#9065ff',
  '--hue-violet-end': '#6a3cf0',
  '--hue-teal': '#1597b0',
  '--hue-teal-end': '#0c6bb0',
  '--hue-green': '#159a63',
  '--hue-green-end': '#0a7f86',
  '--hue-rose': '#f4476f',
  '--hue-rose-end': '#c42d92',
  '--hue-pink': '#e04cb4',
  '--hue-pink-end': '#9340e6',
  '--hue-blue': '#2f8bf5',
  '--hue-blue-end': '#3f58ee',
  '--disc-ink-dark': '#1a1430',
  '--color-viz-1': '#ffa53d',
  '--color-viz-2': '#8a63ff',
  '--color-viz-3': '#22a6c4',
  '--color-viz-4': '#2bb57e',
  '--color-viz-5': '#e85ab8',
  '--color-viz-6': '#4b8dff',
  '--color-success': '#2fc48a',
  '--color-warning': '#ffb347',
  '--color-danger': '#ff5c7a',
}
/**
 * Signature, "aurora": deep ink, cards afloat on it in a faint glow, and a sweep from blue to
 * violet on what is primary or chosen. `--cta-face` is the middle of that sweep.
 */
const SIGNATURE_PALETTE = {
  ...SIGNATURE_HUES,
  '--color-app': '#0a0c16',
  '--color-panel-1': '#0a0c16',
  '--color-panel-2': '#0e111e',
  '--color-panel-3': '#151929',
  '--color-elevated': '#151929',
  '--color-surface-row-hover': '#1e2338',
  '--color-surface-control': '#262c46',
  '--paper': '#0e111e',
  '--sheet': '#0e111e',
  '--scrim': 'rgb(4 5 12 / 0.72)',
  '--color-fg': '#f2f4ff',
  '--color-fg-secondary': '#b4bad6',
  '--color-fg-muted': '#8189a8',
  '--color-fg-inverse': '#ffffff',
  '--color-border-default': 'rgb(157 180 255 / 0.16)',
  '--color-border-strong': 'rgb(157 180 255 / 0.32)',
  // A card's lower end, a little deeper and bluer than its top.
  '--card-end': '#11142a',
  '--card-hi': 'rgb(157 180 255 / 0.12)',
  '--cta-face': '#565cf5',
  '--grad-accent-fill': 'linear-gradient(120deg, #2f6beb, #7c4dff)',
  '--cta-ink': '#ffffff',
  '--color-accent': 'var(--cta-face)',
  '--color-accent-fill': 'var(--cta-face)',
  '--color-accent-text': '#9db4ff',
  '--color-accent-soft': 'rgb(110 120 255 / 0.26)',
  '--color-accent-wash': '#242c55',
  '--color-focus-ring': '#7d8cff',
  '--color-editor-selection': 'rgb(110 120 255 / 0.42)',
  '--color-editor-highlight': '#6b5310',
  '--danger-face': '#d62a50',
  '--color-danger-text': '#ff5c7a',
  '--color-success-text': '#5fe0ab',
  '--color-warning-text': '#ffc870',
  '--well': '#0f1220',
  '--track': '#0f1220',
  '--raised': '#1e2338',
  // Violet with a lighter cast: amber mixed into a dark blue turns olive.
  '--notice-warning': '#2c2b4a',
  '--notice-danger': '#33182f',
  '--mood': '#2b3156',
  '--star': '#ffc04d',
  '--knob': '#f2f4ff',
  '--toggle-track': '#3c4468',
  '--bar': 'rgb(28 33 54 / 0.96)',
  '--tab-ink': '#9aa2c0',
  '--press': 'rgb(0 0 0 / 0.25)',
  '--glow': 'rgb(98 92 255 / 0.36)',
  '--glow-danger': 'rgb(214 42 80 / 0.34)',
  '--glow-card': 'rgb(88 96 255 / 0.12)',
}

/** Bright symbols, for a black tile; journals keep hues of their own, which fill. */
const ONYX_HUES = {
  '--hue-amber': '#ffc24d',
  '--hue-violet': '#b7abff',
  '--hue-teal': '#63d2d8',
  '--hue-green': '#74da9f',
  '--hue-rose': '#ff9189',
  '--hue-pink': '#ff9fd0',
  '--hue-blue': '#82bbff',
  '--hue-danger': '#ff7f88',
  '--hue-accent': '#f4f4f7',
  '--color-viz-1': '#c98a12',
  '--color-viz-2': '#7c6cf0',
  '--color-viz-3': '#1f97a0',
  '--color-viz-4': '#2f9e63',
  '--color-viz-5': '#dd5a94',
  '--color-viz-6': '#3f86e6',
  // The symbol on a journal's own colour.
  '--disc-ink': '#ffffff',
  '--disc-ink-dark': '#17171a',
  '--danger-ink': '#ffffff',
  // A pearl capsule on the black tab bar.
  '--tab-sel-top': '#ffffff',
  '--tab-sel-ink': '#17171a',
}
/**
 * Onyx: a soft, glossy black, which is the cards; the action is pearl. Gloss is a vertical gradient
 * (`-top`, `-mid`, `-end`) and a light along the top edge (`-hi`).
 * `--cta-face` stands in for the whole gradient where one colour is needed.
 */
const ONYX_PALETTE = {
  ...ONYX_HUES,
  '--color-app': '#000000',
  '--color-panel-1': '#000000',
  '--color-panel-2': '#0d0d0f',
  '--color-panel-3': '#1a1a1d',
  '--color-elevated': '#1a1a1d',
  '--color-surface-row-hover': '#29292e',
  '--color-surface-control': '#29292e',
  '--paper': '#0d0d0f',
  '--sheet': '#111113',
  '--scrim': 'rgb(0 0 0 / 0.72)',
  '--color-fg': '#f5f5f7',
  '--color-fg-secondary': '#c3c3ca',
  '--color-fg-muted': '#9d9da6',
  '--color-fg-inverse': '#17171a',
  '--color-border-default': 'rgb(255 255 255 / 0.16)',
  '--color-border-strong': 'rgb(255 255 255 / 0.3)',
  '--card-top': '#27272b',
  '--card-hi': 'rgb(255 255 255 / 0.1)',
  '--cta-face': '#e8e8ec',
  '--cta-top': '#ffffff',
  '--cta-mid': '#ececf0',
  '--cta-end': '#cfcfd6',
  '--cta-hi': 'rgb(255 255 255 / 0.9)',
  '--cta-ink': '#17171a',
  '--color-accent': 'var(--cta-face)',
  '--color-accent-fill': 'var(--cta-face)',
  '--color-accent-text': '#f0f0f3',
  '--color-accent-soft': 'rgb(255 255 255 / 0.18)',
  '--color-accent-wash': '#313137',
  '--color-focus-ring': '#d9d9df',
  '--color-editor-selection': 'rgb(255 255 255 / 0.26)',
  '--color-editor-highlight': '#6b5310',
  '--danger-face': '#cc3247',
  '--danger-top': '#d3384c',
  '--danger-end': '#b9263a',
  '--color-danger-text': '#ff9aa3',
  '--color-success-text': '#5fd6a4',
  '--color-warning-text': '#ffcf6b',
  '--color-success': '#2fb57c',
  '--color-warning': '#e0a01c',
  '--color-danger': '#f0606a',
  '--well': '#0c0c0e',
  '--track': '#0c0c0e',
  '--raised': '#29292e',
  '--raised-top': '#36363c',
  '--raised-hi': 'rgb(255 255 255 / 0.14)',
  '--notice-warning': '#35322c',
  '--notice-danger': '#40272c',
  '--mood': '#3c382f',
  '--star': '#f5b301',
  '--knob': '#eeeef1',
  // On the pearl of a switch that is on.
  '--knob-on': '#1d1d21',
  '--toggle-track': '#7b7b85',
  '--bar': '#212125',
  '--tab-bar': '#212125',
  '--tab-bar-top': '#38383e',
  '--tab-bar-hi': 'rgb(255 255 255 / 0.18)',
  '--tab-ink': '#b4b4bc',
  '--tab-sel': '#e8e8ec',
  '--tab-sel-end': '#cfcfd6',
  '--disc-top': '#4a4a52',
  '--disc-end': '#2c2c31',
  '--disc-hi': 'rgb(255 255 255 / 0.26)',
  '--press': 'rgb(0 0 0 / 0.22)',
  '--shade-card': 'rgb(0 0 0 / 0.5)',
  '--shade-near': 'rgb(0 0 0 / 0.24)',
  '--shade-button': 'rgb(0 0 0 / 0.4)',
  '--shade-bar': 'rgb(0 0 0 / 0.6)',
  '--glow': 'rgb(0 0 0 / 0.42)',
  '--glow-danger': 'var(--glow)',
}

const PALETTES = {
  clay: CLAY_PALETTE,
  clean: CLEAN_PALETTE,
  signature: SIGNATURE_PALETTE,
  onyx: ONYX_PALETTE,
}

/** What follows another token until a palette sets it. */
const DEFAULTS = {
  // The symbol of a disc, the label on red, the one on a segmented control's thumb.
  '--disc-ink': 'var(--cta-ink)',
  '--danger-ink': 'var(--cta-ink)',
  '--thumb-ink': 'var(--cta-ink)',
  // The knob of a switch that is on.
  '--knob-on': 'var(--knob)',
  // The floating tab bar, and its tabs that are not selected; `--bar` is the editor's toolbar.
  '--tab-bar': 'var(--bar)',
  '--tab-ink': 'var(--color-fg-muted)',
}

/**
 * What a skin's controls and surfaces are made of, as flat colours from its palette;
 * mobile/src/theme/unistyles.ts composes the style sets from them. These keys every
 * skin has (the WCAG pairs below use them):
 *
 * `page` is a screen's background, `card` a group's, `paper` the one an entry is
 * written on, `rowPressed` a row under the finger. `secondary` is the plain
 * button, `raised` the round buttons and the chips. `track`, `thumb` and
 * `thumbInk` are the segmented control's, `well` a field's, `star` the favourite's.
 */
const RECIPE = {
  page: 'var(--color-panel-1)',
  card: 'var(--color-elevated)',
  paper: 'var(--paper)',
  rowPressed: 'var(--color-surface-row-hover)',
  ctaFace: 'var(--cta-face)',
  ctaInk: 'var(--cta-ink)',
  dangerFace: 'var(--danger-face)',
  dangerInk: 'var(--danger-ink)',
  secondary: 'var(--color-accent-wash)',
  secondaryInk: 'var(--color-accent-text)',
  raised: 'var(--raised)',
  raisedInk: 'var(--color-fg)',
  well: 'var(--well)',
  track: 'var(--track)',
  thumb: 'var(--cta-face)',
  thumbInk: 'var(--thumb-ink)',
  star: 'var(--star)',
  accentWash: 'var(--color-accent-wash)',
  noticeWarning: 'var(--notice-warning)',
  noticeDanger: 'var(--notice-danger)',
  mood: 'var(--mood)',
  knob: 'var(--knob)',
  knobOn: 'var(--knob-on)',
  toggleTrack: 'var(--toggle-track)',
  sheet: 'var(--sheet)',
  scrim: 'var(--scrim)',
  bar: 'var(--bar)',
  tabBar: 'var(--tab-bar)',
  tabInk: 'var(--tab-ink)',
  press: 'var(--press)',
  // The symbols on a full colour: the light one, the dark one for what is too light for that.
  discInk: 'var(--disc-ink)',
  discInkDark: 'var(--disc-ink-dark)',
}

/** The shadows of Onyx, which still casts them. */
const SHADES = {
  shadeCard: 'var(--shade-card)',
  shadeNear: 'var(--shade-near)',
  shadeButton: 'var(--shade-button)',
  shadeBar: 'var(--shade-bar)',
  glow: 'var(--glow)',
  glowDanger: 'var(--glow-danger)',
}

const RECIPES = {
  signature: {
    ...RECIPE,
    cardEnd: 'var(--card-end)',
    cardHi: 'var(--card-hi)',
    glow: 'var(--glow)',
    glowDanger: 'var(--glow-danger)',
    glowCard: 'var(--glow-card)',
    // Both ends of its icon circles.
    hueAmber: 'var(--hue-amber)',
    hueAmberEnd: 'var(--hue-amber-end)',
    hueViolet: 'var(--hue-violet)',
    hueVioletEnd: 'var(--hue-violet-end)',
    hueTeal: 'var(--hue-teal)',
    hueTealEnd: 'var(--hue-teal-end)',
    hueGreen: 'var(--hue-green)',
    hueGreenEnd: 'var(--hue-green-end)',
    hueRose: 'var(--hue-rose)',
    hueRoseEnd: 'var(--hue-rose-end)',
    huePink: 'var(--hue-pink)',
    huePinkEnd: 'var(--hue-pink-end)',
    hueBlue: 'var(--hue-blue)',
    hueBlueEnd: 'var(--hue-blue-end)',
  },
  clean: {
    ...RECIPE,
    // Its icon squircles.
    hueBlue: 'var(--hue-blue)',
    hueIndigo: 'var(--hue-indigo)',
    hueTeal: 'var(--hue-teal)',
    hueGreen: 'var(--hue-green)',
    hueOrange: 'var(--hue-orange)',
    huePink: 'var(--hue-pink)',
    huePurple: 'var(--hue-purple)',
    hueGray: 'var(--hue-gray)',
  },
  clay: {
    ...RECIPE,
    // The lips under its slabs, a key that stays down, its light.
    ctaLip: 'var(--cta-lip)',
    dangerLip: 'var(--danger-lip)',
    washLip: 'var(--wash-lip)',
    raisedLip: 'var(--raised-lip)',
    toggled: 'var(--toggled)',
    toggleLip: 'var(--toggle-lip)',
    shine: 'var(--shine)',
    cardHi: 'var(--card-hi)',
    // Its icon squircles.
    hueLilac: 'var(--hue-lilac)',
    hueMint: 'var(--hue-mint)',
    huePeach: 'var(--hue-peach)',
    huePink: 'var(--hue-pink)',
    hueSky: 'var(--hue-sky)',
    hueButter: 'var(--hue-butter)',
  },
  onyx: {
    ...RECIPE,
    ...SHADES,
    // The stops of its gradients, from the top, and the light on each one's edge.
    cardTop: 'var(--card-top)',
    cardHi: 'var(--card-hi)',
    ctaTop: 'var(--cta-top)',
    ctaMid: 'var(--cta-mid)',
    ctaEnd: 'var(--cta-end)',
    ctaHi: 'var(--cta-hi)',
    dangerTop: 'var(--danger-top)',
    dangerEnd: 'var(--danger-end)',
    raisedTop: 'var(--raised-top)',
    raisedHi: 'var(--raised-hi)',
    tabBarTop: 'var(--tab-bar-top)',
    tabBarHi: 'var(--tab-bar-hi)',
    tabSelTop: 'var(--tab-sel-top)',
    tabSel: 'var(--tab-sel)',
    tabSelEnd: 'var(--tab-sel-end)',
    tabSelInk: 'var(--tab-sel-ink)',
    discTop: 'var(--disc-top)',
    discEnd: 'var(--disc-end)',
    discHi: 'var(--disc-hi)',
    // The symbols on its black tiles.
    hueAmber: 'var(--hue-amber)',
    hueViolet: 'var(--hue-violet)',
    hueTeal: 'var(--hue-teal)',
    hueGreen: 'var(--hue-green)',
    hueRose: 'var(--hue-rose)',
    huePink: 'var(--hue-pink)',
    hueBlue: 'var(--hue-blue)',
    hueDanger: 'var(--hue-danger)',
    hueAccent: 'var(--hue-accent)',
  },
}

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

/** The other label pairs of every theme. A translucent background lies on the last colour. */
const MATERIAL_PAIRS = [
  ...['m.page', 'm.card', 'm.paper'].flatMap((bg) => [
    ['fg', bg],
    ['fgSecondary', bg],
    ['fgMuted', bg],
    ['accentText', bg],
    ['dangerText', bg],
  ]),
  // What stands on a sheet beside its cards: its title row, an explanation, a flat button.
  ['fg', 'm.sheet'],
  ['fgSecondary', 'm.sheet'],
  ['fgMuted', 'm.sheet'],
  ['accentText', 'm.sheet'],
  // A match in a search result.
  ['accentText', 'accentSoft', 'm.card'],
  ['fg', 'm.rowPressed'],
  ['fgSecondary', 'm.rowPressed'],
  ['m.ctaInk', 'm.ctaFace'],
  ['fgInverse', 'accentFill'],
  ['m.dangerInk', 'm.dangerFace'],
  ['m.secondaryInk', 'm.secondary'],
  ['m.raisedInk', 'm.raised'],
  // The plain button on the page itself is a raised one.
  ['accentText', 'm.raised'],
  // The plain button, the selected tab, a flat button while it is pressed.
  ['accentText', 'm.accentWash'],
  // `caution`'s label.
  ['fg', 'm.secondary'],
  // Text and placeholders in the wells.
  ['fg', 'm.well'],
  ['fgMuted', 'm.well'],
  ['fgSecondary', 'm.track'],
  ['fgMuted', 'm.track'],
  ['m.thumbInk', 'm.thumb'],
  ['warningText', 'm.noticeWarning'],
  ['dangerText', 'm.noticeDanger'],
  // The tab bar's own labels, over what scrolls under it.
  ['m.tabInk', 'm.tabBar', 'm.page'],
  ['m.tabInk', 'm.tabBar', 'm.card'],
  // A picture or a file that is not there yet, in the text (`mediaTheme`).
  ['fgSecondary', 'surfaceControl'],
]

/** Symbols need 3:1 (WCAG 1.4.11). */
const SYMBOL_MIN = 3
const SYMBOL_PAIRS = [
  ['dangerText', 'm.secondary'],
  ['accentText', 'm.secondary'],
  // The favourite star, on its button and in a list row.
  ['m.star', 'm.raised'],
  ['m.star', 'm.card'],
  // The two round buttons under a swiped row (the trash's is a label pair above).
  ['m.discInkDark', 'm.star'],
  // The dot of the sync status.
  ['success', 'm.card'],
  ['warning', 'm.card'],
  ['danger', 'm.card'],
  // What is selected is known by its fill: beside what is not, and on what it stands on.
  ['m.ctaFace', 'm.raised'],
  ['m.ctaFace', 'm.card'],
  ['m.ctaFace', 'm.page'],
  ['m.ctaFace', 'm.sheet'],
  ['m.ctaFace', 'm.track'],
]

/** What only one skin draws. */
const SKIN_PAIRS = {
  clay: {
    // A format key that is on.
    labels: [['accentText', 'm.toggled']],
    symbols: [
      ...['ctaFace', 'dangerFace', 'hueLilac', 'hueMint', 'huePeach', 'huePink', 'hueSky', 'hueButter'].map(
        (fill) => ['m.discInkDark', `m.${fill}`],
      ),
      // The switch: off and on, and one beside the other.
      ['m.knob', 'm.toggleTrack'],
      ['m.knobOn', 'm.ctaFace'],
      ['m.ctaFace', 'm.toggleTrack'],
    ],
  },
  clean: {
    labels: [],
    symbols: ['Blue', 'Indigo', 'Teal', 'Green', 'Orange', 'Pink', 'Purple', 'Gray']
      .map((hue) => ['m.discInk', `m.hue${hue}`])
      .concat([['m.discInk', 'm.dangerFace']]),
  },
  signature: {
    // Both ends of its gradients, under what is written on them.
    labels: [
      ['m.ctaInk', 'm.ctaStart'],
      ['m.ctaInk', 'm.ctaEnd'],
      ...['fg', 'fgSecondary', 'fgMuted', 'accentText', 'dangerText'].map((ink) => [ink, 'm.cardEnd']),
      ['accentText', 'accentSoft', 'm.cardEnd'],
    ],
    symbols: [
      ...['ctaStart', 'ctaEnd'].flatMap((stop) =>
        ['raised', 'card', 'cardEnd', 'page', 'sheet', 'track'].map((under) => [`m.${stop}`, `m.${under}`]),
      ),
      ...['Violet', 'Teal', 'Green', 'Rose', 'Pink', 'Blue'].flatMap((hue) => [
        ['m.discInk', `m.hue${hue}`],
        ['m.discInk', `m.hue${hue}End`],
      ]),
      ['m.discInk', 'm.dangerFace'],
      ['m.discInkDark', 'm.hueAmber'],
      ['m.discInkDark', 'm.hueAmberEnd'],
    ],
  },
  onyx: {
    // Every stop of a gradient, under what is written on it.
    labels: [
      ...['fg', 'fgSecondary', 'fgMuted', 'accentText', 'dangerText'].map((ink) => [ink, 'm.cardTop']),
      ['accentText', 'accentSoft', 'm.cardTop'],
      ['successText', 'm.card'],
      ['successText', 'm.cardTop'],
      ['warningText', 'm.card'],
      ['warningText', 'm.cardTop'],
      ...['ctaTop', 'ctaMid', 'ctaEnd'].map((stop) => ['m.ctaInk', `m.${stop}`]),
      ...['dangerTop', 'dangerEnd'].map((stop) => ['m.dangerInk', `m.${stop}`]),
      ['fg', 'm.raisedTop'],
      ['accentText', 'm.raisedTop'],
      ['m.tabInk', 'm.tabBarTop'],
      ...['tabSelTop', 'tabSel', 'tabSelEnd'].map((stop) => ['m.tabSelInk', `m.${stop}`]),
      // The keys of the editor's toolbar.
      ['fg', 'm.bar'],
      ['fgMuted', 'm.bar'],
      // A plain button while it is pressed.
      ['accentText', 'accentSoft', 'm.secondary'],
      ...['viz1', 'viz2', 'viz3', 'viz4', 'viz5', 'viz6'].map((hue) => ['fg', `tint.${hue}`, 'm.cardTop']),
    ],
    symbols: [
      ...['m.star', 'success', 'warning', 'danger'].map((ink) => [ink, 'm.cardTop']),
      ['m.star', 'm.raisedTop'],
      ...['ctaTop', 'ctaMid', 'ctaEnd'].flatMap((stop) =>
        ['raised', 'raisedTop', 'card', 'cardTop', 'page', 'sheet', 'track'].map((under) => [
          `m.${stop}`,
          `m.${under}`,
        ]),
      ),
      ['m.ctaFace', 'm.raisedTop'],
      ['m.ctaFace', 'm.cardTop'],
      // A format key that is on.
      ...['ctaTop', 'ctaMid', 'ctaEnd'].map((stop) => [`m.${stop}`, 'm.bar']),
      // The switch: off and on, and one beside the other.
      ['m.knob', 'm.toggleTrack'],
      ['m.toggleTrack', 'm.card'],
      ['m.toggleTrack', 'm.cardTop'],
      ['m.ctaMid', 'm.toggleTrack'],
      ...['ctaTop', 'ctaMid', 'ctaEnd'].map((stop) => ['m.knobOn', `m.${stop}`]),
      // The selected tab on its bar.
      ...['tabSelTop', 'tabSelEnd'].flatMap((stop) => [
        [`m.${stop}`, 'm.tabBar'],
        [`m.${stop}`, 'm.tabBarTop'],
      ]),
      // The rings: a focused field, the selected skin.
      ...['m.card', 'm.cardTop', 'm.well', 'm.page', 'm.sheet'].map((under) => ['focusRing', under]),
      ...['m.card', 'm.cardTop', 'm.accentWash'].map((under) => ['accent', under]),
      ...['Amber', 'Violet', 'Teal', 'Green', 'Rose', 'Pink', 'Blue', 'Danger', 'Accent'].flatMap(
        (hue) => [
          [`m.hue${hue}`, 'm.discTop'],
          [`m.hue${hue}`, 'm.discEnd'],
        ],
      ),
    ],
  },
}

/**
 * How strong a journal's colour is under its name, over the page or a card. `OWN_TINT` in
 * mobile/src/theme/unistyles.ts has the same value.
 */
const OWN_TINT = 0.22
const JOURNAL_HUES = ['viz1', 'viz2', 'viz3', 'viz4', 'viz5', 'viz6']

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
  const skin = theme.match(/^[a-z]+/)[0]
  clips = skin !== 'clay'
  for (const [name, css] of Object.entries({ ...DEFAULTS, ...PALETTES[skin] })) props.set(name, css)
  const value = (name) => resolve(props, name, theme)

  const colors = {}
  for (const name of colorNames) colors[camel(name.slice('--color-'.length))] = hex(value(name), `${theme} ${name}`)

  const material = {}
  for (const [key, css] of Object.entries(RECIPES[skin])) {
    material[key] = hex(resolveValue(props, css, theme), `${theme} material.${key}`)
  }
  if (skin === 'signature') {
    Object.assign(material, gradient(value('--grad-accent-fill'), `${theme} --grad-accent-fill`))
  }

  const set = { ...colors }
  for (const [key, color] of Object.entries(material)) set[`m.${key}`] = color

  const labels = (pairs) => pairs.map(([fg, bg, under]) => ({ fg, bg, under, min: WCAG_MIN }))
  const symbols = (pairs) => pairs.map(([fg, bg, under]) => ({ fg, bg, under, min: SYMBOL_MIN }))
  const pairs = [
    ...labels(WCAG_PAIRS),
    ...labels(MATERIAL_PAIRS),
    ...labels(SKIN_PAIRS[skin].labels),
    ...symbols(SYMBOL_PAIRS),
    ...symbols(SKIN_PAIRS[skin].symbols),
  ]
  const alpha = Math.round(OWN_TINT * 255).toString(16)
  // A journal's name on its colour is mixed toward `fg` until it passes (`journalChip` in
  // src/lib/journalColors.ts, whose test has the names themselves): `fg` must pass.
  for (const hue of JOURNAL_HUES) {
    set[`tint.${hue}`] = set[hue] + alpha
    pairs.push(...labels(['m.page', 'm.card'].map((under) => ['fg', `tint.${hue}`, under])))
  }
  for (const { fg, bg, under, min } of pairs) {
    const ratio = wcagContrast(opaque(set[fg], theme, fg), opaque(over(set[bg], set[under]), theme, bg))
    let status = ratio >= min ? 'ok' : 'FAIL'
    if (status !== 'ok') failed = true
    else if (min !== WCAG_MIN) status = `ok (symbol, ${min}:1)`
    const pair = `${fg} on ${bg}${under ? ` over ${under}` : ''}`
    wcagRows.push({ theme, pair, ratio, status })
  }

  const radii = {}
  for (const [level, variantClass] of Object.entries(CORNER_RADII)) {
    const variantProps = cascade(decls, variantClass ? [...classes, variantClass] : classes)
    radii[level] = {}
    for (const [key, name] of Object.entries(RADII)) {
      radii[level][key] = px(resolve(variantProps, name, `${theme}.${level}`), `${theme} ${name}`)
    }
  }

  const fonts = {}
  for (const [key, name] of Object.entries(FONTS)) fonts[key] = fontStack(value(name))

  themes[theme] = { colors, material, radii, fonts }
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
      'Generated by mobile/scripts/export-design-tokens.mjs from src/styles/globals.css and its own palettes (`pnpm tokens:export`). Do not edit.',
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
  console.error(`WCAG: a declared pair is below its minimum`)
  process.exit(1)
}

function printWcag() {
  const rows = wcagRows.map((r) => [r.theme, r.pair, r.ratio.toFixed(2), r.status])
  const head = ['theme', 'pair', 'ratio', 'status']
  const widths = head.map((h, i) => Math.max(h.length, ...rows.map((r) => r[i].length)))
  for (const r of [head, ...rows]) console.log(r.map((c, i) => c.padEnd(widths[i])).join('  '))
}
