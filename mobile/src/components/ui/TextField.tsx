import { useState } from 'react';
import { TextInput, type TextInputProps } from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

/** A one-line text field. Focus colours its border, with no ring or glow around it. */
export function TextField(
  props: Omit<TextInputProps, 'style' | 'placeholderTextColor' | 'onFocus' | 'onBlur'>,
) {
  const { theme } = useUnistyles();
  const [focused, setFocused] = useState(false);
  return (
    <TextInput
      {...props}
      onFocus={() => setFocused(true)}
      onBlur={() => setFocused(false)}
      placeholderTextColor={theme.colors.fgMuted}
      style={[styles.field, focused && styles.focused]}
    />
  );
}

const styles = StyleSheet.create((theme) => ({
  field: {
    minHeight: theme.space(13),
    // Baloo 2 sits about 2 pt high in its line.
    paddingTop: theme.space(1),
    paddingHorizontal: theme.space(4),
    borderWidth: 1,
    borderRadius: theme.radii.md,
    borderColor: theme.colors.borderDefault,
    backgroundColor: theme.colors.surfaceControl,
    ...theme.type.body,
    color: theme.colors.fg,
  },
  focused: {
    borderColor: theme.colors.accent,
  },
}));
