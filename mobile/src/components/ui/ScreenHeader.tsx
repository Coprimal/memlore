import type { ReactNode } from 'react';
import { Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { useLargeText } from '@/src/hooks/useLargeText';

import { Title } from './Title';

/**
 * The header a tab draws itself, below the status bar. A string `title` or
 * `caption` gets the header's text style; a node (a pressable title, a caption
 * with a testID) brings its own. With large text the title has the whole width, and
 * the caption and the buttons are under it.
 */
export function ScreenHeader(props: { title: ReactNode; caption?: ReactNode; right?: ReactNode }) {
  const { title, caption, right } = props;
  const large = useLargeText();
  const heading = typeof title === 'string' ? <Title type="screenTitle">{title}</Title> : title;
  const note =
    typeof caption === 'string' ? <Text style={styles.caption}>{caption}</Text> : caption;
  const end = right ? <View style={[styles.end, large && styles.endBelow]}>{right}</View> : null;
  return (
    <View style={[styles.header, large && styles.headerLarge]}>
      {/* First, so the shadow of the buttons falls over it. */}
      <View pointerEvents="none" style={styles.fade} />
      {large ? (
        <>
          {heading}
          {note || end ? (
            <View style={styles.below}>
              {note}
              {end}
            </View>
          ) : null}
        </>
      ) : (
        <>
          <View style={styles.start}>
            {heading}
            {note}
          </View>
          {end}
        </>
      )}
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
  headerLarge: {
    flexDirection: 'column',
    alignItems: 'stretch',
    gap: theme.space(1),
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
  // The buttons go on a line of their own when the caption leaves them no room.
  below: {
    flexDirection: 'row',
    flexWrap: 'wrap',
    alignItems: 'center',
    gap: theme.space(3),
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
  // On the right, where they are beside a title.
  endBelow: {
    marginLeft: 'auto',
  },
}));
