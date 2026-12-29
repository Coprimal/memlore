import type { ReactNode } from 'react';
import { Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

/**
 * The header a tab draws itself, below the status bar. A string `title` or
 * `caption` gets the header's text style; a node (a pressable title, a caption
 * with a testID) brings its own.
 */
export function ScreenHeader(props: { title: ReactNode; caption?: ReactNode; right?: ReactNode }) {
  const { title, caption, right } = props;
  return (
    <View style={styles.header}>
      <View style={styles.start}>
        {typeof title === 'string' ? (
          <Text accessibilityRole="header" style={styles.title}>
            {title}
          </Text>
        ) : (
          title
        )}
        {typeof caption === 'string' ? <Text style={styles.caption}>{caption}</Text> : caption}
      </View>
      {right ? <View style={styles.end}>{right}</View> : null}
    </View>
  );
}

const styles = StyleSheet.create((theme, rt) => ({
  header: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(3),
    paddingTop: rt.insets.top + theme.space(2),
    paddingBottom: theme.space(2),
    paddingHorizontal: theme.space(5),
    backgroundColor: theme.colors.panel1,
  },
  start: {
    flex: 1,
    // As tall as an IconButton, so a header without one keeps the same height.
    minHeight: theme.space(11),
    justifyContent: 'center',
  },
  title: {
    ...theme.type.screenTitle,
    // Baloo 2 sits about 6 pt high in its line at this size: level with the buttons.
    top: theme.space(1.5),
    color: theme.colors.fg,
  },
  caption: {
    ...theme.type.caption,
    color: theme.colors.fgMuted,
  },
  end: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(2),
  },
}));
