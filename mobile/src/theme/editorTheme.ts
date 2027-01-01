import { useWindowDimensions } from 'react-native';

import type { EditorTheme } from '@/editor/EntryEditorDom';
import { useTheme } from '@/src/hooks/useTheme';
import { typeCap } from '@/src/theme/unistyles';

/** The live theme's values for `EntryEditorDom` (its `editorTheme` prop). */
export function useEditorTheme(): EditorTheme {
  const { theme } = useTheme();
  const { colors, radii, editorFont, type } = theme;
  // The phone's text size does not reach a WebView by itself. Not whole pixels: the native
  // stand-in's text is not either, and its lines would break elsewhere.
  const { fontScale } = useWindowDimensions();
  return {
    fontFamily: editorFont.family,
    fontEmbedded: editorFont.embedded,
    // Like the desktop, whose headings follow the chosen entry font (`applyFont` in src/lib/themeColors.ts).
    headingFontFamily: editorFont.family,
    // It stops where the entry's title does, or the text would be larger than its title.
    fontSize:
      Math.round(type.prose.fontSize * Math.min(fontScale, typeCap(type.prose.fontSize)) * 100) / 100,
    text: colors.fg,
    muted: colors.fgMuted,
    page: colors.paper,
    link: colors.accentText,
    selection: colors.editorSelection,
    accent: colors.accent,
    tick: colors.fgInverse,
    highlight: colors.editorHighlight,
    quoteBar: colors.borderStrong,
    quoteText: colors.fgSecondary,
    code: colors.surfaceControl,
    rule: colors.borderDefault,
    radius: radii.sm,
  };
}
