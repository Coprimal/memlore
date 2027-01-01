import { type SFSymbol, SymbolView } from 'expo-symbols';
import type { ReactNode } from 'react';
import {
  type AccessibilityState,
  type AccessibilityValue,
  type StyleProp,
  Text,
  type ViewStyle,
} from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { Slab } from './Slab';

import { CONTROL_TEXT_CAP } from '@/src/hooks/useLargeText';
import { useTheme } from '@/src/hooks/useTheme';

/**
 * A small choice or filter: a chip, in the accent while `selected`. In a
 * sideways scroll view, leave room above and below it: the lip and the shadow
 * would be cut.
 */
export function Pill(props: {
  testID: string;
  label: string;
  selected: boolean;
  /** At rest in the accent's wash instead of a plain chip: a tag. */
  outline?: boolean;
  /** Shares the line's width with the chips beside it, and pads its label less. */
  fill?: boolean;
  disabled?: boolean;
  /** What it does, when its label is only a value. */
  accessibilityLabel?: string;
  role?: 'button' | 'checkbox' | 'radio';
  /** Instead of its own: selected, or checked for a checkbox and a radio. */
  accessibilityState?: AccessibilityState;
  accessibilityValue?: AccessibilityValue;
  accessibilityHint?: string;
  /** Before the label (a colour dot). */
  leading?: ReactNode;
  /** After the label (a chevron). */
  symbol?: SFSymbol;
  onPress: () => void;
  /** For its place in a row (`maxWidth`). */
  style?: StyleProp<ViewStyle>;
}) {
  const { theme } = useTheme();
  const slab = props.selected ? 'selected' : props.outline ? 'outline' : 'raised';
  const color = theme.material.slab[slab].label;
  const checkable = props.role === 'checkbox' || props.role === 'radio';
  return (
    <Slab
      variant={slab}
      small
      shape="chip"
      testID={props.testID}
      accessibilityRole={props.role ?? 'button'}
      // Its text only: iOS would add the name of its symbol ("Journal, go down") and its emoji.
      accessibilityLabel={props.accessibilityLabel ?? props.label}
      accessibilityState={
        props.accessibilityState ??
        (checkable ? { checked: props.selected } : { selected: props.selected })
      }
      accessibilityValue={props.accessibilityValue}
      accessibilityHint={props.accessibilityHint}
      disabled={props.disabled}
      // 40 pt chips, 44 pt to touch.
      hitSlop={4}
      onPress={props.onPress}
      style={[styles.pill, props.fill && styles.fill, props.style]}
      faceStyle={[styles.face, props.fill && styles.faceFill]}
    >
      {props.leading}
      <Text
        style={[styles.label, { color }]}
        maxFontSizeMultiplier={CONTROL_TEXT_CAP}
        numberOfLines={1}
        // Three moods share a narrow phone's line; "Không ổn" was cut there.
        adjustsFontSizeToFit={props.fill}
        minimumFontScale={0.75}
      >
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
    top: theme.textDrop.md,
  },
}));
