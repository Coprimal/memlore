import { type SFSymbol, SymbolView } from 'expo-symbols';
import { useEffect, useState } from 'react';
import { AccessibilityInfo, Pressable } from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

import { raised } from './raised';

/** The OS "Reduce Motion" setting, live. Buttons skip their press scale while it is on. */
export function useReduceMotion(): boolean {
  const [reduce, setReduce] = useState(false);
  useEffect(() => {
    let active = true;
    void AccessibilityInfo.isReduceMotionEnabled().then((on) => {
      if (active) setReduce(on);
    });
    const subscription = AccessibilityInfo.addEventListener('reduceMotionChanged', setReduce);
    return () => {
      active = false;
      subscription.remove();
    };
  }, []);
  return reduce;
}

/** A round clay button with an SF Symbol. `accent` is the screen's primary action. */
export function IconButton(props: {
  symbol: SFSymbol;
  accessibilityLabel: string;
  onPress: () => void;
  testID?: string;
  variant?: 'control' | 'accent';
  size?: 44 | 56;
  disabled?: boolean;
}) {
  const { theme } = useUnistyles();
  const reduceMotion = useReduceMotion();
  const accent = props.variant === 'accent';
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
        tintColor={accent ? theme.colors.fgInverse : theme.colors.fgSecondary}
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
