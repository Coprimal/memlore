import { type SFSymbol, SymbolView } from 'expo-symbols';
import { Pressable } from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

import { useReduceMotion } from '@/src/hooks/useReduceMotion';

import { raised } from './raised';

/**
 * A round clay button with an SF Symbol. `accent` is the screen's primary
 * action; `danger` is `control` with a red symbol.
 */
export function IconButton(props: {
  symbol: SFSymbol;
  accessibilityLabel: string;
  onPress: () => void;
  testID?: string;
  variant?: 'control' | 'accent' | 'danger';
  size?: 44 | 56;
  disabled?: boolean;
}) {
  const { theme } = useUnistyles();
  const reduceMotion = useReduceMotion();
  const accent = props.variant === 'accent';
  const tint = {
    control: theme.colors.fgSecondary,
    accent: theme.colors.fgInverse,
    danger: theme.colors.dangerText,
  }[props.variant ?? 'control'];
  const large = props.size === 56;
  return (
    <Pressable
      testID={props.testID}
      accessibilityRole="button"
      accessibilityLabel={props.accessibilityLabel}
      disabled={props.disabled}
      onPress={props.onPress}
      style={({ pressed }) => [
        styles.button,
        large ? styles.large : styles.regular,
        accent ? styles.accent : styles.control,
        pressed && (accent ? styles.accentPressed : styles.controlPressed),
        pressed && !reduceMotion && styles.scaled,
        props.disabled && styles.disabled,
      ]}
    >
      <SymbolView
        name={props.symbol}
        tintColor={tint}
        size={large ? 24 : 20}
      />
    </Pressable>
  );
}

const styles = StyleSheet.create((theme) => ({
  button: {
    alignItems: 'center',
    justifyContent: 'center',
    boxShadow: raised(theme.elevation[1]),
  },
  regular: {
    width: theme.space(11),
    height: theme.space(11),
    borderRadius: theme.space(5.5),
  },
  large: {
    width: theme.space(14),
    height: theme.space(14),
    borderRadius: theme.space(7),
  },
  control: {
    borderWidth: StyleSheet.hairlineWidth,
    borderColor: theme.colors.borderCard,
    backgroundColor: theme.colors.surfaceControl,
  },
  controlPressed: {
    backgroundColor: theme.colors.surfaceControlHover,
  },
  accent: {
    backgroundColor: theme.colors.accentFill,
  },
  // Not `accentHover`: on Clay dark it is a light blue that the white symbol vanishes on.
  accentPressed: {
    opacity: 0.85,
  },
  scaled: {
    transform: [{ scale: 0.97 }],
  },
  disabled: {
    opacity: 0.48,
  },
}));
