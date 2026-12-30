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
// The colours of the four skins are mobile's own (PALETTES): the desktop's are warm
// paper, greys and outlines, and on the phone the user asked for a brighter, livelier
// app that separates by fill and space (2026-12-29). Radii, fonts and the gradient of
// Signature's primary button still are the desktop's, and so are all the values of the
// two dark Signature surfaces the phone does not ship (NOT_SHIPPED). Onyx is only the
// phone's: what is not a colour of its palette (radii, fonts) is Signature's, and its
// type is in mobile/src/theme/unistyles.ts.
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
  '.dark.surface-soft',
  '.dark.surface-lumen',
  ':root.ds-clean',
  ':root.dark.ds-clean',
  ':root.ds-clay',
  ':root.dark.ds-clay',
]
const RADIUS_VARIANTS = ['medium', 'high']

/** The themes, named after their skin: the classes `src/lib/designSystem.ts` stamps on <html>. */
const THEMES = {
  signatureLight: ['ds-signature'],
  signatureDark: ['ds-signature', 'dark'],
  signatureDarkSoft: ['ds-signature', 'dark', 'surface-soft'],
  signatureDarkLumen: ['ds-signature', 'dark', 'surface-lumen'],
  cleanLight: ['ds-clean'],
  cleanDark: ['ds-clean', 'dark'],
  clayLight: ['ds-clay'],
  clayDark: ['ds-clay', 'dark'],
  onyxLight: ['ds-signature'],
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

/** Themes that are exported for later and drawn nowhere: the desktop's own values, with no recipe, and only the base pairs are checked. */
const NOT_SHIPPED = ['signatureDarkSoft', 'signatureDarkLumen']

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
    '--shade-card': 'rgb(0 0 0 / 0.36)',
    '--shade-near': 'rgb(0 0 0 / 0.12)',
    '--shade-button': 'rgb(0 0 0 / 0.35)',
    '--shade-bar': 'rgb(0 0 0 / 0.5)',
    '--glow': 'rgb(99 99 242 / 0.5)',
    '--glow-danger': 'rgb(217 57 74 / 0.36)',
  },
}

const CLEAN_HUES = {
  // A calm set under a white symbol: two blues, a teal, a slate.
  '--hue-azure': '#0b72e7',
  '--hue-violet': '#7a63f1',
  '--hue-teal': '#0d8f98',
  '--hue-slate': '#5f7390',
  '--disc-ink-dark': '#0f1b2d',
  '--color-viz-1': '#b7791f',
  '--color-viz-2': 'var(--hue-violet)',
  '--color-viz-3': 'var(--hue-teal)',
  '--color-viz-4': '#2f9e5f',
  '--color-viz-5': '#e0567a',
  '--color-viz-6': '#2f86e8',
  '--color-success': '#16a06a',
  '--color-warning': '#d08a00',
  '--color-danger': '#e5484d',
}
/**
 * Clean on mobile: a white page with flat pale-blue fills on it and one azure, nothing
 * cast and nothing drawn around. The same tokens as Clay's, less what only a slab has.
 */
const CLEAN_PALETTE = {
  light: {
    ...CLEAN_HUES,
    '--color-app': '#ffffff',
    '--color-panel-1': '#ffffff',
    '--color-panel-2': '#f7faff',
    '--color-panel-3': '#f0f5fd',
    '--color-elevated': '#f0f5fd',
    '--color-surface-row-hover': '#e2ebf8',
    // A picture that is not there yet, code: on the page and on a card.
    '--color-surface-control': '#e2ebf8',
    '--paper': '#ffffff',
    '--sheet': '#ffffff',
    '--scrim': 'rgb(15 27 45 / 0.4)',
    '--color-fg': '#0f1b2d',
    '--color-fg-secondary': '#46566c',
    '--color-fg-muted': '#5a697f',
    '--color-fg-inverse': '#ffffff',
    '--color-border-default': 'rgb(11 95 196 / 0.16)',
    '--color-border-strong': 'rgb(11 95 196 / 0.28)',
    '--cta-face': '#0b72e7',
    '--cta-ink': '#ffffff',
    '--color-accent': 'var(--cta-face)',
    '--color-accent-fill': 'var(--cta-face)',
    '--color-accent-text': '#0a5fc4',
    '--color-accent-soft': 'rgb(11 114 231 / 0.12)',
    '--color-accent-wash': '#dcebff',
    '--color-focus-ring': 'var(--cta-face)',
    '--color-editor-selection': 'rgb(11 114 231 / 0.26)',
    '--color-editor-highlight': '#ffe58a',
    '--danger-face': '#d92d43',
    '--color-danger-text': '#bf2339',
    '--color-success-text': '#0b7a50',
    '--color-warning-text': '#8a5a00',
    // Deeper than in dark, to show as a dot on a card.
    '--color-warning': '#bb7900',
    '--well': '#e2ebf8',
    '--track': '#e2ebf8',
    '--raised': '#e5eefb',
    '--notice-warning': '#fff1cd',
    '--notice-danger': '#fde3e7',
    '--mood': '#ffeebf',
    '--star': '#bb7900',
    '--swipe-favorite': 'var(--mood)',
    '--swipe-favorite-ink': 'var(--star)',
    '--knob': '#ffffff',
    '--toggle-track': '#aebfd6',
    '--bar': '#f0f5fd',
    '--press': 'rgb(10 60 130 / 0.12)',
  },
  dark: {
    ...CLEAN_HUES,
    '--color-app': '#0a111b',
    '--color-panel-1': '#0a111b',
    '--color-panel-2': '#0f1824',
    '--color-panel-3': '#152030',
    '--color-elevated': '#152030',
    '--color-surface-row-hover': '#1d2b40',
    '--color-surface-control': '#1d2b40',
    '--paper': '#0a111b',
    '--sheet': '#0d1622',
    '--scrim': 'rgb(2 5 10 / 0.72)',
    '--color-fg': '#eef4ff',
    '--color-fg-secondary': '#aebbce',
    '--color-fg-muted': '#8796ab',
    '--color-fg-inverse': '#ffffff',
    '--color-border-default': 'rgb(140 190 255 / 0.18)',
    '--color-border-strong': 'rgb(140 190 255 / 0.32)',
    '--cta-face': '#0b72e7',
    '--cta-ink': '#ffffff',
    '--color-accent': 'var(--cta-face)',
    '--color-accent-fill': 'var(--cta-face)',
    '--color-accent-text': '#8cbeff',
    '--color-accent-soft': 'rgb(64 146 255 / 0.26)',
    '--color-accent-wash': '#15315a',
    '--color-focus-ring': '#4a9bff',
    '--color-editor-selection': 'rgb(64 146 255 / 0.4)',
    '--color-editor-highlight': '#6b5310',
    '--danger-face': '#d92d43',
    '--color-danger-text': '#ff9aa4',
    '--color-success-text': '#5fd6a4',
    '--color-warning-text': '#ffcf6b',
    '--well': '#0d1622',
    '--track': '#0d1622',
    '--raised': '#1d2b40',
    // Blue with a lighter cast: amber mixed into a dark blue turns olive.
    '--notice-warning': '#26354e',
    '--notice-danger': '#3b2440',
    '--mood': '#2b3b56',
    '--star': '#f5b301',
    // Full, where the light theme has its pale tint: that tint is a slate in dark, and looked off.
    '--swipe-favorite': 'var(--star)',
    '--swipe-favorite-ink': 'var(--disc-ink-dark)',
    '--knob': '#dbe6f7',
    '--toggle-track': '#3a4d69',
    '--bar': '#152030',
    '--press': 'rgb(0 0 0 / 0.25)',
  },
}

const SIGNATURE_HUES = {
  // Vivid, under a white symbol; the amber takes a dark one.
  '--hue-amber': '#ffb020',
  '--hue-violet': '#7c4dff',
  '--hue-teal': '#0095a8',
  '--hue-green': '#12a05f',
  '--hue-rose': '#f0436f',
  '--hue-pink': '#dd3fa4',
  '--hue-blue': '#1a88e8',
  '--disc-ink-dark': '#0d1f38',
  '--color-viz-1': '#d98a00',
  '--color-viz-2': 'var(--hue-violet)',
  '--color-viz-3': 'var(--hue-teal)',
  '--color-viz-4': 'var(--hue-green)',
  '--color-viz-5': 'var(--hue-pink)',
  '--color-viz-6': 'var(--hue-blue)',
  '--color-success': 'var(--hue-green)',
  '--color-warning': '#d98a00',
  '--color-danger': 'var(--hue-rose)',
}
/**
 * Signature on mobile: white cards that float over a blue-white canvas in blue shadows,
 * and the accent's gradient (the desktop's `--grad-accent-fill`) on what is primary or
 * chosen. `--cta-face` is that gradient's lighter end.
 */
const SIGNATURE_PALETTE = {
  light: {
    ...SIGNATURE_HUES,
    '--color-app': '#eaf3ff',
    '--color-panel-1': '#eaf3ff',
    '--color-panel-2': '#f5f9ff',
    '--color-panel-3': '#ffffff',
    '--color-elevated': '#ffffff',
    '--color-surface-row-hover': '#eff6ff',
    '--color-surface-control': '#e4effc',
    '--paper': '#ffffff',
    '--sheet': 'var(--color-panel-1)',
    '--scrim': 'rgb(9 34 66 / 0.42)',
    '--color-fg': '#0d1f38',
    '--color-fg-secondary': '#465a76',
    '--color-fg-muted': '#586c88',
    '--color-fg-inverse': '#ffffff',
    '--color-border-default': 'rgb(0 99 176 / 0.16)',
    '--color-border-strong': 'rgb(0 99 176 / 0.28)',
    '--cta-face': '#0079c7',
    '--cta-ink': '#ffffff',
    '--color-accent': 'var(--cta-face)',
    '--color-accent-fill': 'var(--cta-face)',
    '--color-accent-text': '#0063b0',
    '--color-accent-soft': 'rgb(0 121 199 / 0.13)',
    '--color-accent-wash': '#d8ecff',
    '--color-focus-ring': 'var(--cta-face)',
    '--color-editor-selection': 'rgb(0 121 199 / 0.28)',
    '--color-editor-highlight': '#ffe066',
    '--danger-face': '#d92d43',
    '--color-danger-text': '#bf2339',
    '--color-success-text': '#0b7a50',
    '--color-warning-text': '#8a5a00',
    // Deeper than in dark, to show as a dot on a card.
    '--color-warning': '#cc8500',
    '--well': '#e7f0fc',
    '--track': '#e4eefb',
    '--raised': '#ffffff',
    '--notice-warning': '#fff0c9',
    '--notice-danger': '#fee2e7',
    '--mood': '#ffedc2',
    '--star': '#cc8500',
    '--knob': '#ffffff',
    '--toggle-track': '#a9bfda',
    '--bar': 'rgb(255 255 255 / 0.9)',
    '--press': 'rgb(6 40 90 / 0.14)',
    // Light and shade: always the accent's blue.
    '--shade-card': 'rgb(20 84 160 / 0.13)',
    '--shade-near': 'rgb(20 84 160 / 0.07)',
    '--shade-button': 'rgb(20 84 160 / 0.18)',
    '--shade-bar': 'rgb(20 84 160 / 0.24)',
    '--glow': 'rgb(0 121 199 / 0.42)',
    '--glow-danger': 'rgb(217 45 67 / 0.32)',
  },
  dark: {
    ...SIGNATURE_HUES,
    '--color-app': '#0f1930',
    '--color-panel-1': '#0f1930',
    '--color-panel-2': '#142039',
    '--color-panel-3': '#1b2948',
    '--color-elevated': '#1b2948',
    '--color-surface-row-hover': '#24355a',
    '--color-surface-control': '#2a3c64',
    '--paper': '#142039',
    '--sheet': '#142039',
    '--scrim': 'rgb(4 8 16 / 0.7)',
    '--color-fg': '#f1f6ff',
    '--color-fg-secondary': '#b9c6db',
    '--color-fg-muted': '#99a8c0',
    '--color-fg-inverse': '#ffffff',
    '--color-border-default': 'rgb(124 196 255 / 0.18)',
    '--color-border-strong': 'rgb(124 196 255 / 0.32)',
    '--cta-face': '#0079c7',
    '--cta-ink': '#ffffff',
    '--color-accent': 'var(--cta-face)',
    '--color-accent-fill': 'var(--cta-face)',
    '--color-accent-text': '#7cc8ff',
    '--color-accent-soft': 'rgb(60 170 255 / 0.26)',
    '--color-accent-wash': '#1a3d63',
    '--color-focus-ring': '#43b0ff',
    '--color-editor-selection': 'rgb(60 170 255 / 0.4)',
    '--color-editor-highlight': '#6b5310',
    '--danger-face': '#d92d43',
    '--color-danger-text': '#ff9aa4',
    '--color-success-text': '#5fd6a4',
    '--color-warning-text': '#ffcf6b',
    '--well': '#111d36',
    '--track': '#111d36',
    '--raised': '#1e2b4a',
    // Blue with a lighter cast: amber mixed into a dark blue turns olive.
    '--notice-warning': '#2c4069',
    '--notice-danger': '#47294e',
    '--mood': '#33487a',
    '--star': '#f5b301',
    '--knob': '#e3ecfa',
    '--toggle-track': '#455b8a',
    '--bar': 'rgb(33 49 86 / 0.92)',
    '--press': 'rgb(0 0 0 / 0.25)',
    '--shade-card': 'rgb(3 7 16 / 0.42)',
    '--shade-near': 'rgb(3 7 16 / 0.16)',
    '--shade-button': 'rgb(3 7 16 / 0.36)',
    '--shade-bar': 'rgb(3 7 16 / 0.55)',
    '--glow': 'rgb(0 128 220 / 0.45)',
    '--glow-danger': 'rgb(217 45 67 / 0.36)',
  },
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
  // A pearl capsule on the black tab bar, in light and dark.
  '--tab-sel-top': '#ffffff',
  '--tab-sel-ink': '#17171a',
  '--swipe-favorite': '#f5b301',
  '--swipe-favorite-ink': '#17171a',
}
/**
 * Onyx: a soft, glossy black. In light it is the action, the icon tiles and the tab bar on
 * a warm grey page with white cards; in dark it is the cards, and the action is pearl. Gloss
 * is a vertical gradient (`-top`, `-mid`, `-end`) and a light along the top edge (`-hi`).
 * `--cta-face` stands in for the whole gradient where one colour is needed.
 */
const ONYX_PALETTE = {
  light: {
    ...ONYX_HUES,
    '--color-app': '#f1eff1',
    '--color-panel-1': '#f1eff1',
    '--color-panel-2': '#f8f7f8',
    '--color-panel-3': '#ffffff',
    '--color-elevated': '#ffffff',
    '--color-surface-row-hover': '#ebe9ec',
    '--color-surface-control': '#e6e4e8',
    '--paper': '#ffffff',
    '--sheet': 'var(--color-panel-1)',
    '--scrim': 'rgb(20 19 23 / 0.42)',
    '--color-fg': '#1b1b1e',
    '--color-fg-secondary': '#4e4d54',
    '--color-fg-muted': '#62616a',
    '--color-fg-inverse': '#ffffff',
    '--color-border-default': 'rgb(27 27 30 / 0.14)',
    '--color-border-strong': 'rgb(27 27 30 / 0.28)',
    '--card-top': '#ffffff',
    '--card-hi': 'rgb(255 255 255 / 0)',
    '--cta-face': '#2a2a2e',
    '--cta-top': '#5b5b63',
    '--cta-mid': '#34343a',
    '--cta-end': '#1d1d21',
    '--cta-hi': 'rgb(255 255 255 / 0.32)',
    '--cta-ink': '#ffffff',
    '--color-accent': 'var(--cta-face)',
    '--color-accent-fill': 'var(--cta-face)',
    '--color-accent-text': '#1f1f23',
    '--color-accent-soft': 'rgb(27 27 30 / 0.12)',
    '--color-accent-wash': '#e6e4e8',
    '--color-focus-ring': 'var(--cta-face)',
    '--color-editor-selection': 'rgb(27 27 30 / 0.18)',
    '--color-editor-highlight': '#ffe58a',
    '--danger-face': '#cb2d42',
    '--danger-top': '#d13a4f',
    '--danger-end': '#b92338',
    '--color-danger-text': '#b5223a',
    '--color-success-text': '#0b7a50',
    '--color-warning-text': '#805200',
    '--color-success': '#16935f',
    '--color-warning': '#b87700',
    '--color-danger': '#d9434f',
    '--well': '#edebee',
    '--track': '#e5e3e7',
    '--raised': '#ffffff',
    '--raised-top': '#ffffff',
    '--raised-hi': 'rgb(255 255 255 / 0)',
    '--notice-warning': '#fbeecb',
    '--notice-danger': '#fbe2e6',
    '--mood': '#fbebc4',
    '--star': '#b87700',
    '--knob': '#ffffff',
    '--toggle-track': '#8d8b93',
    '--bar': '#ffffff',
    '--tab-bar': '#1f1f23',
    '--tab-bar-top': '#4c4c54',
    '--tab-bar-hi': 'rgb(255 255 255 / 0.26)',
    '--tab-ink': '#c6c5cc',
    '--tab-sel': '#f4f4f6',
    '--tab-sel-end': '#dcdce2',
    '--disc-top': '#54545c',
    '--disc-end': '#222226',
    '--disc-hi': 'rgb(255 255 255 / 0.3)',
    '--press': 'rgb(255 255 255 / 0.14)',
    // Light and shade: neutral.
    '--shade-card': 'rgb(30 27 36 / 0.09)',
    '--shade-near': 'rgb(30 27 36 / 0.06)',
    '--shade-button': 'rgb(30 27 36 / 0.13)',
    '--shade-bar': 'rgb(20 19 24 / 0.34)',
    '--glow': 'rgb(20 20 24 / 0.3)',
    '--glow-danger': 'var(--glow)',
  },
  dark: {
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
  },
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
  // The symbol on a full colour: a white one, a dark one on what is too light for that.
  discInk: 'var(--disc-ink)',
  discInkDark: 'var(--disc-ink-dark)',
}

/** The shadows of the skins that cast any. */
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
    ...SHADES,
    // Its icon circles.
    hueAmber: 'var(--hue-amber)',
    hueViolet: 'var(--hue-violet)',
    hueTeal: 'var(--hue-teal)',
    hueGreen: 'var(--hue-green)',
    hueRose: 'var(--hue-rose)',
    huePink: 'var(--hue-pink)',
    hueBlue: 'var(--hue-blue)',
  },
  clean: {
    ...RECIPE,
    // The favourite under a swiped row.
    swipeFavorite: 'var(--swipe-favorite)',
    swipeFavoriteInk: 'var(--swipe-favorite-ink)',
    // Its icon squircles.
    hueAzure: 'var(--hue-azure)',
    hueViolet: 'var(--hue-violet)',
    hueTeal: 'var(--hue-teal)',
    hueSlate: 'var(--hue-slate)',
  },
  clay: {
    ...RECIPE,
    ...SHADES,
    // The lips under its slabs, a key that stays down, its light.
    ctaLip: 'var(--cta-lip)',
    dangerLip: 'var(--danger-lip)',
    washLip: 'var(--wash-lip)',
    raisedLip: 'var(--raised-lip)',
    toggled: 'var(--toggled)',
    toggleLip: 'var(--toggle-lip)',
    shine: 'var(--shine)',
    // Its icon squircles.
    hueGrape: 'var(--hue-grape)',
    hueMint: 'var(--hue-mint)',
    huePink: 'var(--hue-pink)',
    hueSky: 'var(--hue-sky)',
    hueSunflower: 'var(--disc-sunflower)',
    hueCoral: 'var(--hue-coral)',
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
    // The favourite under a swiped row.
    swipeFavorite: 'var(--swipe-favorite)',
    swipeFavoriteInk: 'var(--swipe-favorite-ink)',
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

/** Label pairs of the shipped themes. A translucent background lies on the last colour. */
const SHIPPED_PAIRS = [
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

/** The symbol on the full colours of a skin's icon discs. */
const onDiscs = (...fills) =>
  ['ctaFace', 'dangerFace', ...fills].map((fill) => ['m.discInk', `m.${fill}`])

/** What only one skin draws. */
const SKIN_PAIRS = {
  clay: {
    // A format key that is on.
    labels: [['accentText', 'm.toggled']],
    symbols: [
      ...onDiscs('hueGrape', 'hueMint', 'huePink', 'hueSky', 'hueCoral'),
      ['m.discInkDark', 'm.hueSunflower'],
    ],
  },
  clean: {
    labels: [],
    symbols: [
      ...onDiscs('hueAzure', 'hueViolet', 'hueTeal', 'hueSlate'),
      // The favourite under a swiped row.
      ['m.swipeFavoriteInk', 'm.swipeFavorite'],
    ],
  },
  signature: {
    // Both ends of its gradient, under a label.
    labels: [
      ['m.ctaInk', 'm.ctaStart'],
      ['m.ctaInk', 'm.ctaEnd'],
    ],
    symbols: [
      ...onDiscs('hueViolet', 'hueTeal', 'hueGreen', 'hueRose', 'huePink', 'hueBlue'),
      ['m.discInkDark', 'm.hueAmber'],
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
      ['m.swipeFavoriteInk', 'm.swipeFavorite'],
    ],
  },
}

/**
 * How strong a journal's colour is under its name, over the page or a card. `OWN_TINT` in
 * mobile/src/theme/unistyles.ts has the same two values.
 */
const OWN_TINT = { light: 0.16, dark: 0.22 }
const JOURNAL_HUES = ['viz1', 'viz2', 'viz3', 'viz4', 'viz5', 'viz6']

/**
 * Overrides of a desktop value that fails a WCAG pair above, applied after it resolves,
 * and recorded in docs/LATER.md. The value is another token of the same theme. A skin the
 * phone ships has its own palette and needs none.
 *
 * `accent`: in the dark themes the chrome accent is art-directed light
 * (globals.css, comment on `--color-accent-fill`: it "only clears ~2.3–3.6:1
 * against white — fine for icons and short chrome, not for wrapped
 * paragraphs"), and mobile paints `accent` under labels.
 */
const MOBILE_OVERRIDES = {
  signatureDarkSoft: { accent: '--color-accent-fill' },
  signatureDarkLumen: { accent: '--color-accent-fill' },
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
  const mode = classes.includes('dark') ? 'dark' : 'light'
  const shipped = !NOT_SHIPPED.includes(theme)
  clips = skin !== 'clay'
  if (shipped) {
    const palette = { ...DEFAULTS, ...PALETTES[skin][mode] }
    for (const [name, css] of Object.entries(palette)) props.set(name, css)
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
  if (shipped) {
    for (const [key, css] of Object.entries(RECIPES[skin])) {
      material[key] = hex(resolveValue(props, css, theme), `${theme} material.${key}`)
    }
    if (skin === 'signature') {
      Object.assign(material, gradient(value('--grad-accent-fill'), `${theme} --grad-accent-fill`))
    }
  }
  for (const [key, color] of Object.entries(material)) desktop[`m.${key}`] = color

  const mobile = { ...desktop, ...colors }
  const labels = (pairs) => pairs.map(([fg, bg, under]) => ({ fg, bg, under, min: WCAG_MIN }))
  const symbols = (pairs) => pairs.map(([fg, bg, under]) => ({ fg, bg, under, min: SYMBOL_MIN }))
  const pairs = labels(WCAG_PAIRS)
  if (shipped) {
    pairs.push(
      ...labels(SHIPPED_PAIRS),
      ...labels(SKIN_PAIRS[skin].labels),
      ...symbols(SYMBOL_PAIRS),
      ...symbols(SKIN_PAIRS[skin].symbols),
    )
    const alpha = Math.round(OWN_TINT[mode] * 255).toString(16)
    // A journal's name on its colour is mixed toward `fg` until it passes (`journalChip` in
    // src/lib/journalColors.ts, whose test has the names themselves): `fg` must pass.
    for (const hue of JOURNAL_HUES) {
      desktop[`tint.${hue}`] = mobile[`tint.${hue}`] = mobile[hue] + alpha
      pairs.push(...labels(['m.page', 'm.card'].map((under) => ['fg', `tint.${hue}`, under])))
    }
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
