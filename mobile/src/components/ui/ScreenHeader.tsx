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
      {/* First, so the shadow of the buttons falls over it. */}
      <View pointerEvents="none" style={styles.fade} />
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
    paddingHorizontal: theme.layout.gutter,
    backgroundColor: theme.colors.page,
    experimental_backgroundImage: theme.material.headerWash,
    // Over the list under it, which would cut the shadow of the buttons.
    zIndex: 1,
  },
  // What scrolls out under the header goes softly.
  fade: {
    position: 'absolute',
    bottom: -theme.space(3),
    left: 0,
    right: 0,
    height: theme.space(3),
    experimental_backgroundImage: theme.material.fadeDown,
  },
  start: {
    flex: 1,
    // As tall as an IconButton, so a header without one keeps the same height.
    minHeight: theme.control.icon + theme.rise.md,
    justifyContent: 'center',
  },
  title: {
    ...theme.type.screenTitle,
    color: theme.colors.fg,
  },
  caption: {
    ...theme.type.caption,
    color: theme.colors.fgMuted,
  },
  end: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(3),
  },
}));
