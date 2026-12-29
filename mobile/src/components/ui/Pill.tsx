import { type SFSymbol, SymbolView } from 'expo-symbols';
import type { ReactNode } from 'react';
import { type AccessibilityState, type StyleProp, Text, type ViewStyle } from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

import { Slab } from './Slab';

/**
 * A small choice or filter: a chip, the primary slab while `selected`. In a
 * sideways scroll view, leave room above and below it: the lip and the shadow
 * would be cut.
 */
export function Pill(props: {
  testID: string;
  label: string;
  selected: boolean;
  /** At rest an accent outline instead of a plain slab: a tag, a filter. */
  outline?: boolean;
  /** Shares the line's width with the chips beside it, and pads its label less. */
  fill?: boolean;
  disabled?: boolean;
  /** What it does, when its label is only a value. */
  accessibilityLabel?: string;
  role?: 'button' | 'checkbox' | 'radio';
  accessibilityState?: AccessibilityState;
  /** Before the label (a colour dot). */
  leading?: ReactNode;
  /** After the label (a chevron). */
  symbol?: SFSymbol;
  onPress: () => void;
  /** For its place in a row (`maxWidth`). */
  style?: StyleProp<ViewStyle>;
}) {
  const { theme } = useUnistyles();
  const slab = props.selected ? 'primary' : props.outline ? 'outline' : 'secondary';
  const color = theme.clay.slab[slab].label;
  return (
    <Slab
      variant={slab}
      small
      shape="chip"
      testID={props.testID}
      accessibilityRole={props.role ?? 'button'}
      accessibilityLabel={props.accessibilityLabel}
      accessibilityState={props.accessibilityState}
      disabled={props.disabled}
      // 40 pt chips, 44 pt to touch.
      hitSlop={4}
      onPress={props.onPress}
      style={[styles.pill, props.fill && styles.fill, props.style]}
      faceStyle={[styles.face, props.fill && styles.faceFill]}
    >
      {props.leading}
      <Text style={[styles.label, { color }]} numberOfLines={1}>
        {props.label}
      </Text>
      {props.symbol ? <SymbolView name={props.symbol} tintColor={color} size={12} /> : null}
    </Slab>
  );
}

const styles = StyleSheet.create((theme) => ({
  pill: {
    // A long label ends in dots and does not leave the line.
    maxWidth: '100%',
  },
  // On the slab, never on what is in it.
  fill: {
    flexGrow: 1,
    flexShrink: 1,
  },
  faceFill: {
    paddingHorizontal: theme.space(2.5),
  },
  face: {
    gap: theme.space(1.5),
    minWidth: theme.space(12),
    minHeight: theme.control.sm,
    paddingVertical: theme.space(1.5),
    paddingHorizontal: theme.space(4),
  },
  label: {
    flexShrink: 1,
    ...theme.type.buttonSmall,
    // Baloo 2 sits about 2 pt high in its line.
    top: theme.space(0.5),
  },
}));
