import { ActivityIndicator, Pressable, Text, View } from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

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
  const { theme } = useUnistyles();
  return (
    <View style={styles.header}>
      <View style={styles.side}>
        {props.left ? <HeaderButton button={props.left} /> : null}
      </View>
      <Text accessibilityRole="header" style={styles.title} numberOfLines={1}>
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
    <Pressable
      testID={button.testID}
      accessibilityRole="button"
      accessibilityState={{ disabled: button.disabled }}
      disabled={button.disabled}
      hitSlop={10}
      onPress={button.onPress}
      style={({ pressed }) => (button.disabled ? styles.disabled : pressed && styles.pressed)}
    >
      <Text style={[styles.label, props.strong && styles.strong]}>{button.label}</Text>
    </Pressable>
  );
}

const styles = StyleSheet.create((theme) => ({
  header: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(3),
    // Uneven: Baloo 2 sits about 2 pt high in its line.
    paddingTop: theme.space(4.5),
    paddingBottom: theme.space(3.5),
    paddingHorizontal: theme.space(5),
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
    ...theme.type.bodyStrong,
    color: theme.colors.fg,
  },
  label: {
    ...theme.type.body,
    color: theme.colors.accentText,
  },
  strong: {
    ...theme.type.bodyStrong,
  },
  pressed: {
    opacity: 0.6,
  },
  disabled: {
    opacity: 0.48,
  },
}));
