import { type SFSymbol, SymbolView } from 'expo-symbols';
import { Pressable, Text } from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

import { raised } from '@/src/components/ui/raised';
import { useReduceMotion } from '@/src/hooks/useReduceMotion';

/**
 * The app's one text button. `danger` is `secondary` with a red label; `ghostDanger` sits on the page
 * or a card, without a surface of its own.
 */
export function ActionButton(props: {
  testID: string;
  label: string;
  variant?: 'primary' | 'secondary' | 'danger' | 'ghost' | 'ghostDanger';
  symbol?: SFSymbol;
  /** A smaller button for a list row or a header. */
  compact?: boolean;
  disabled?: boolean;
  onPress: () => void;
}) {
  const { theme } = useUnistyles();
  const variant = props.variant ?? 'primary';
  const reduceMotion = useReduceMotion();
  // The same colours as the labels below.
  const tint = {
    primary: theme.colors.fgInverse,
    secondary: theme.colors.fg,
    danger: theme.colors.dangerText,
    ghost: theme.colors.accentText,
    ghostDanger: theme.colors.dangerText,
  }[variant];
  return (
    <Pressable
      testID={props.testID}
      accessibilityRole="button"
      disabled={props.disabled}
      // 36 pt when compact, 44 pt to touch.
      hitSlop={props.compact ? 4 : undefined}
      onPress={props.onPress}
      style={({ pressed }) => [
        styles.button,
        props.compact && styles.compact,
        styles[variant],
        pressed && styles[`${variant}Pressed`],
        pressed && !reduceMotion && styles.scaled,
        props.disabled && styles.disabled,
      ]}
    >
      {props.symbol ? (
        <SymbolView
          name={props.symbol}
          tintColor={tint}
          size={props.compact ? 16 : 20}
          style={styles.symbol}
        />
      ) : null}
      <Text
        style={[styles.label, props.compact && styles.compactLabel, styles[`${variant}Label`]]}
      >
        {props.label}
      </Text>
    </Pressable>
  );
}

const styles = StyleSheet.create((theme) => ({
  button: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'center',
    gap: theme.space(2),
    // Uneven: Baloo 2 sits about 2 pt high in its line, so this centres the label.
    paddingTop: theme.space(3.5),
    paddingBottom: theme.space(2.5),
    paddingHorizontal: theme.space(4),
    borderRadius: theme.radii.button,
  },
  compact: {
    gap: theme.space(1.5),
    paddingTop: theme.space(2.5),
    paddingBottom: theme.space(1.5),
    paddingHorizontal: theme.space(3),
  },
  primary: {
    backgroundColor: theme.colors.accentFill,
    boxShadow: raised(theme.elevation[1]),
  },
  // Not `accentHover`: on Clay dark it is a light blue that the white label vanishes on.
  primaryPressed: {
    opacity: 0.85,
  },
  secondary: {
    borderWidth: StyleSheet.hairlineWidth,
    borderColor: theme.colors.borderCard,
    backgroundColor: theme.colors.surfaceControl,
    boxShadow: raised(theme.elevation[1]),
  },
  secondaryPressed: {
    backgroundColor: theme.colors.surfaceControlHover,
  },
  // Not `dangerBg`: on Clay dark a full-width block of it outshines the whole screen.
  danger: {
    borderWidth: StyleSheet.hairlineWidth,
    borderColor: theme.colors.borderCard,
    backgroundColor: theme.colors.surfaceControl,
    boxShadow: raised(theme.elevation[1]),
  },
  dangerPressed: {
    backgroundColor: theme.colors.surfaceControlHover,
  },
  ghost: {},
  // Not `accentSoft`: `accentText` on it is under 4.5:1 on Clay light.
  ghostPressed: {
    backgroundColor: theme.colors.surfaceRowHover,
  },
  ghostDanger: {},
  ghostDangerPressed: {
    backgroundColor: theme.colors.surfaceRowHover,
  },
  scaled: {
    transform: [{ scale: 0.97 }],
  },
  disabled: {
    opacity: 0.48,
  },
  // Back to the middle of the button (see `paddingTop`).
  symbol: {
    top: -theme.space(0.5),
  },
  label: {
    flexShrink: 1,
    textAlign: 'center',
    ...theme.type.bodyStrong,
  },
  compactLabel: {
    ...theme.type.label,
  },
  primaryLabel: {
    color: theme.colors.fgInverse,
  },
  secondaryLabel: {
    color: theme.colors.fg,
  },
  // Not `dangerFg`: that one is for `dangerBg`, and unreadable on a dark surface.
  dangerLabel: {
    color: theme.colors.dangerText,
  },
  ghostLabel: {
    color: theme.colors.accentText,
  },
  ghostDangerLabel: {
    color: theme.colors.dangerText,
  },
}));
