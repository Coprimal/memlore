import type { EditorTheme } from '@/editor/EntryEditorDom';
import { useTheme } from '@/src/hooks/useTheme';

/** The live theme's values for `EntryEditorDom` (its `editorTheme` prop). */
export function useEditorTheme(): EditorTheme {
  const { theme } = useTheme();
  const { colors, radii, editorFont } = theme;
  return {
    fontFamily: editorFont.family,
    fontEmbedded: editorFont.embedded,
    // Like the desktop, whose headings follow the chosen entry font (`applyFont` in src/lib/themeColors.ts).
    headingFontFamily: editorFont.family,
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
