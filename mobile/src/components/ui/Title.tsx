import { type StyleProp, Text, type TextStyle } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { useLargeText } from '@/src/hooks/useLargeText';
import { useTheme } from '@/src/hooks/useTheme';
import { typeCap } from '@/src/theme/unistyles';

/**
 * A screen's or a sheet's title, or the wordmark. With large text it stops at the type's ceiling
 * and has one line for each word at most, so a word too long for its line shrinks the title and
 * is not split.
 */
export function Title(props: {
  type: 'wordmark' | 'screenTitle' | 'section';
  children: string;
  /** False for a wordmark over the title that names the screen. */
  header?: boolean;
  /** Where the lines are few: a longer title shrinks until it fits them. */
  maxLines?: number;
  /** For its place (`flex`) and its alignment. */
  style?: StyleProp<TextStyle>;
}) {
  const { theme } = useTheme();
  const large = useLargeText();
  const words = props.children.trim().split(/\s+/).length;
  return (
    <Text
      accessibilityRole={props.header === false ? undefined : 'header'}
      style={[styles[props.type], props.style]}
      maxFontSizeMultiplier={typeCap(theme.type[props.type].fontSize)}
      numberOfLines={large ? Math.min(words, props.maxLines ?? words) : undefined}
      adjustsFontSizeToFit={large}
      minimumFontScale={0.5}
    >
      {props.children}
    </Text>
  );
}

const styles = StyleSheet.create((theme) => ({
  wordmark: {
    ...theme.type.wordmark,
    color: theme.colors.fg,
  },
  screenTitle: {
    ...theme.type.screenTitle,
    color: theme.colors.fg,
  },
  section: {
    ...theme.type.section,
    color: theme.colors.fg,
  },
}));
