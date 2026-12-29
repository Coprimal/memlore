import { type SFSymbol, SymbolView } from 'expo-symbols';
import type { ReactNode } from 'react';
import { type AccessibilityState, Pressable, Text } from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

/** A small choice or filter: filled with the accent while `selected`. */
export function Pill(props: {
  testID: string;
  label: string;
  selected: boolean;
  disabled?: boolean;
  role?: 'button' | 'checkbox' | 'radio';
  accessibilityState?: AccessibilityState;
  /** Before the label (a colour dot). */
  leading?: ReactNode;
  /** After the label (a chevron). */
  symbol?: SFSymbol;
  onPress: () => void;
}) {
  const { theme } = useUnistyles();
  const { selected } = props;
  return (
    <Pressable
      testID={props.testID}
      accessibilityRole={props.role ?? 'button'}
      accessibilityState={props.accessibilityState}
      disabled={props.disabled}
      // 36 pt pills, 44 pt to touch.
      hitSlop={4}
      onPress={props.onPress}
      style={({ pressed }) => [
        styles.pill,
        selected && styles.selected,
        pressed && (selected ? styles.selectedPressed : styles.pillPressed),
      ]}
    >
      {props.leading}
      <Text style={[styles.label, selected && styles.selectedLabel]} numberOfLines={1}>
        {props.label}
      </Text>
      {props.symbol ? (
        <SymbolView
          name={props.symbol}
          tintColor={selected ? theme.colors.fgInverse : theme.colors.fgMuted}
          size={12}
        />
      ) : null}
    </Pressable>
  );
}

const styles = StyleSheet.create((theme) => ({
  pill: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'center',
    gap: theme.space(1.5),
    minWidth: theme.space(11),
    minHeight: theme.space(9),
    paddingVertical: theme.space(1.5),
    paddingHorizontal: theme.space(3),
    borderWidth: StyleSheet.hairlineWidth,
    borderColor: theme.colors.borderCard,
    borderRadius: theme.radii.button,
    backgroundColor: theme.colors.surfaceControl,
  },
  pillPressed: {
    backgroundColor: theme.colors.surfaceControlHover,
  },
  selected: {
    borderColor: theme.colors.accentFill,
    backgroundColor: theme.colors.accentFill,
  },
  // Not `accentHover`: on Clay dark it is a light blue that the white label vanishes on.
  selectedPressed: {
    opacity: 0.85,
  },
  label: {
    flexShrink: 1,
    ...theme.type.label,
    // Baloo 2 sits about 2 pt high in its line.
    top: theme.space(0.5),
    color: theme.colors.fgSecondary,
  },
  selectedLabel: {
    color: theme.colors.fgInverse,
  },
}));
