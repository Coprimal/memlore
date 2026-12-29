import { useUnistyles } from 'react-native-unistyles';

import type { EditorTheme } from '@/editor/EntryEditorDom';

/** The live theme's values for `EntryEditorDom` (its `editorTheme` prop). */
export function useEditorTheme(): EditorTheme {
  const { theme } = useUnistyles();
  const { colors, radii, type } = theme;
  return {
    fontFamily: type.prose.fontFamily,
    // Like the desktop, whose headings follow the chosen entry font (`applyFont` in src/lib/themeColors.ts).
    headingFontFamily: type.prose.fontFamily,
    text: colors.fg,
    muted: colors.fgMuted,
    page: colors.panel1,
    link: colors.accentText,
    selection: colors.editorSelection,
    accent: colors.accent,
    highlight: colors.editorHighlight,
    quoteBar: colors.borderStrong,
    quoteText: colors.fgSecondary,
    code: colors.surfaceControl,
    rule: colors.borderDefault,
    radius: radii.sm,
  };
}
