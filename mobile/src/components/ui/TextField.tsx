import { type SFSymbol, SymbolView } from 'expo-symbols';
import { useState } from 'react';
import { TextInput, type TextInputProps, View } from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

/**
 * A text field, one line unless `multiline`. Focus colours its border, with no
 * ring or glow around it. With a `symbol` before the text it is a search
 * field: lower, as it sits above a list and not in a form.
 */
export function TextField({
  symbol,
  ...props
}: Omit<TextInputProps, 'style' | 'placeholderTextColor' | 'onFocus' | 'onBlur'> & {
  symbol?: SFSymbol;
}) {
  const { theme } = useUnistyles();
  const [focused, setFocused] = useState(false);
  const input = (
    <TextInput
      {...props}
      onFocus={() => setFocused(true)}
      onBlur={() => setFocused(false)}
      placeholderTextColor={theme.colors.fgMuted}
      style={[
        styles.field,
        props.multiline && styles.multiline,
        symbol && styles.search,
        focused && styles.focused,
      ]}
    />
  );
  if (!symbol) return input;
  return (
    <View>
      {input}
      <View pointerEvents="none" style={styles.symbol}>
        <SymbolView name={symbol} tintColor={theme.colors.fgMuted} size={18} />
      </View>
    </View>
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
  multiline: {
    minHeight: theme.space(24),
    paddingTop: theme.space(3.5),
    paddingBottom: theme.space(2.5),
    textAlignVertical: 'top',
  },
  search: {
    minHeight: theme.space(11),
    paddingTop: theme.space(1.5),
    paddingLeft: theme.space(10.5),
    paddingRight: theme.space(2.5),
  },
  symbol: {
    position: 'absolute',
    top: 0,
    bottom: 0,
    left: theme.space(3.5),
    justifyContent: 'center',
  },
  focused: {
    borderColor: theme.colors.accent,
  },
}));
