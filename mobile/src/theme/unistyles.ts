import type { TextStyle } from 'react-native';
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
 * wordmark and entry titles, Nunito for entry text. Spread one and add a colour.
 */
const type = {
  wordmark: { fontFamily: 'Fraunces', fontWeight: '600', fontSize: 34, lineHeight: 40 },
  entryTitle: { fontFamily: 'Fraunces', fontWeight: '600', fontSize: 26, lineHeight: 32 },
  rowTitle: { fontFamily: 'Fraunces', fontWeight: '600', fontSize: 18, lineHeight: 24 },
  screenTitle: { fontFamily: 'Baloo 2', fontWeight: '700', fontSize: 28, lineHeight: 34 },
  section: { fontFamily: 'Baloo 2', fontWeight: '600', fontSize: 15, lineHeight: 20 },
  body: { fontFamily: 'Baloo 2', fontWeight: '400', fontSize: 17, lineHeight: 24 },
  bodyStrong: { fontFamily: 'Baloo 2', fontWeight: '600', fontSize: 17, lineHeight: 24 },
  label: { fontFamily: 'Baloo 2', fontWeight: '500', fontSize: 15, lineHeight: 20 },
  caption: { fontFamily: 'Baloo 2', fontWeight: '400', fontSize: 13, lineHeight: 18 },
  tab: { fontFamily: 'Baloo 2', fontWeight: '500', fontSize: 11, lineHeight: 14 },
  prose: { fontFamily: 'Nunito', fontWeight: '400', fontSize: 17, lineHeight: 25.5 },
  preview: { fontFamily: 'Nunito', fontWeight: '400', fontSize: 15, lineHeight: 21 },
} as const satisfies Record<string, TextStyle>;

function makeTheme(t: ThemeTokens) {
  return {
    colors: t.colors,
    radii: t.radii[DEFAULT_CORNER_RADIUS],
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
  light: makeTheme(tokens.themes.clayLight),
  dark: makeTheme(tokens.themes.clayDark),
  signatureLight: makeTheme(tokens.themes.signatureLight),
  signatureDark: makeTheme(tokens.themes.signatureDark),
  signatureDarkSoft: makeTheme(tokens.themes.signatureDarkSoft),
  signatureDarkLumen: makeTheme(tokens.themes.signatureDarkLumen),
  cleanLight: makeTheme(tokens.themes.cleanLight),
  cleanDark: makeTheme(tokens.themes.cleanDark),
  clayLight: makeTheme(tokens.themes.clayLight),
  clayDark: makeTheme(tokens.themes.clayDark),
};

type AppThemes = typeof appThemes;

declare module 'react-native-unistyles' {
  export interface UnistylesThemes extends AppThemes {}
}

StyleSheet.configure({
  themes: appThemes,
  settings: { adaptiveThemes: true },
});
