import { Pressable, Text } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { useReduceMotion } from '@/src/components/ui/IconButton';
import { raised } from '@/src/components/ui/raised';

/** The app's one text button. */
export function ActionButton(props: {
  testID: string;
  label: string;
  variant?: 'primary' | 'secondary' | 'danger' | 'ghost';
  disabled?: boolean;
  onPress: () => void;
}) {
  const variant = props.variant ?? 'primary';
  const reduceMotion = useReduceMotion();
  return (
    <Pressable
      testID={props.testID}
      accessibilityRole="button"
      disabled={props.disabled}
      onPress={props.onPress}
      style={({ pressed }) => [
        styles.button,
        styles[variant],
        pressed && styles[`${variant}Pressed`],
        pressed && !reduceMotion && styles.scaled,
        props.disabled && styles.disabled,
      ]}
    >
      <Text style={[styles.label, styles[`${variant}Label`]]}>{props.label}</Text>
    </Pressable>
  );
}

const styles = StyleSheet.create((theme) => ({
  button: {
    alignItems: 'center',
    // Uneven: Baloo 2 sits about 2 pt high in its line, so this centres the label.
    paddingTop: theme.space(3.5),
    paddingBottom: theme.space(2.5),
    paddingHorizontal: theme.space(4),
    borderRadius: theme.radii.button,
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
  danger: {
    borderWidth: StyleSheet.hairlineWidth,
    borderColor: theme.colors.dangerBorder,
    backgroundColor: theme.colors.dangerBg,
    boxShadow: raised(theme.elevation[1]),
  },
  dangerPressed: {
    backgroundColor: theme.colors.dangerBorder,
  },
  ghost: {},
  // Not `accentSoft`: `accentText` on it is under 4.5:1 on Clay light.
  ghostPressed: {
    backgroundColor: theme.colors.surfaceRowHover,
  },
  scaled: {
    transform: [{ scale: 0.97 }],
  },
  disabled: {
    opacity: 0.48,
  },
  label: {
    ...theme.type.bodyStrong,
  },
  primaryLabel: {
    color: theme.colors.fgInverse,
  },
  secondaryLabel: {
    color: theme.colors.fg,
  },
  dangerLabel: {
    color: theme.colors.dangerFg,
  },
  ghostLabel: {
    color: theme.colors.accentText,
  },
}));
