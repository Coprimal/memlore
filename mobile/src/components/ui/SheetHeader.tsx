import { ActivityIndicator, Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { Slab } from './Slab';

import { useTheme } from '@/src/hooks/useTheme';

export type SheetButton = {
  label: string;
  onPress: () => void;
  testID?: string;
  disabled?: boolean;
};

/**
 * A sheet's title row: what leaves it on the left (Cancel, Close), what
 * finishes it on the right (Done, Save).
 */
export function SheetHeader(props: {
  title: string;
  left?: SheetButton;
  right?: SheetButton;
  /** A spinner where the right button would be. */
  spinner?: boolean;
}) {
  const { theme } = useTheme();
  return (
    <View style={styles.header}>
      <View style={styles.side}>{props.left ? <HeaderButton button={props.left} /> : null}</View>
      <Text
        accessibilityRole="header"
        style={styles.title}
        numberOfLines={1}
        // A long title beside "Cancel" on a narrow phone.
        adjustsFontSizeToFit
        minimumFontScale={0.75}
      >
        {props.title}
      </Text>
      <View style={[styles.side, styles.right]}>
        {props.right ? <HeaderButton button={props.right} strong /> : null}
        {props.spinner ? <ActivityIndicator color={theme.colors.fgMuted} /> : null}
      </View>
    </View>
  );
}

function HeaderButton(props: { button: SheetButton; strong?: boolean }) {
  const { button } = props;
  return (
    <Slab
      variant="ghost"
      shape="chip"
      testID={button.testID}
      accessibilityState={{ disabled: button.disabled }}
      disabled={button.disabled}
      // 40 pt high, 44 pt to touch.
      hitSlop={4}
      onPress={button.onPress}
      faceStyle={styles.button}
    >
      <Text style={[styles.label, props.strong && styles.strong]}>{button.label}</Text>
    </Slab>
  );
}

const BUTTON_PADDING = 12;

const styles = StyleSheet.create((theme) => ({
  header: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(2),
    paddingTop: theme.space(3),
    paddingBottom: theme.space(1),
    // With the buttons' own padding, their labels are on the sheet's gutter.
    paddingHorizontal: theme.layout.gutter - BUTTON_PADDING,
  },
  // As wide on both sides, so the title is centred; a longer label takes its own width.
  side: {
    flexGrow: 1,
    minWidth: theme.space(13),
    alignItems: 'flex-start',
  },
  right: {
    alignItems: 'flex-end',
  },
  title: {
    flexShrink: 1,
    textAlign: 'center',
    ...theme.type.section,
    color: theme.colors.fg,
  },
  button: {
    minHeight: theme.control.sm,
    paddingHorizontal: BUTTON_PADDING,
  },
  label: {
    ...theme.type.body,
    top: theme.textDrop.md,
    color: theme.material.slab.ghost.label,
  },
  strong: {
    ...theme.type.button,
  },
}));
