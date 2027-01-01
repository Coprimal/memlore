import { type SFSymbol, SymbolView } from 'expo-symbols';
import { useState } from 'react';
import { TextInput, type TextInputProps, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { useTheme } from '@/src/hooks/useTheme';

/**
 * A text field: one line unless `multiline`. Focus colours
 * the line inside its edge, with no glow around it. With a `symbol` before the
 * text it is a search field: a lower capsule, and a surface of its own, as it sits above a
 * list and not in a form's card.
 */
export function TextField({
  symbol,
  ...props
}: Omit<
  TextInputProps,
  'style' | 'placeholderTextColor' | 'selectionColor' | 'onFocus' | 'onBlur'
> & {
  symbol?: SFSymbol;
}) {
  const { theme } = useTheme();
  const [focused, setFocused] = useState(false);
  const input = (
    <TextInput
      {...props}
      onFocus={() => setFocused(true)}
      onBlur={() => setFocused(false)}
      placeholderTextColor={theme.colors.fgMuted}
      // The caret too.
      selectionColor={theme.colors.focusRing}
      style={[
        styles.field,
        props.multiline && styles.multiline,
        symbol && styles.search,
        focused && (symbol ? styles.searchFocused : styles.focused),
      ]}
    />
  );
  if (!symbol) return input;
  return (
    <View>
      {input}
      <View pointerEvents="none" style={styles.symbol}>
        <SymbolView name={symbol} tintColor={theme.colors.fgMuted} size={theme.symbol.sm} />
      </View>
    </View>
  );
}

const styles = StyleSheet.create((theme) => ({
  field: {
    ...theme.material.well.rest,
    minHeight: theme.control.field,
    paddingTop: theme.textDrop.md * 2,
    paddingHorizontal: theme.space(4.5),
    borderRadius: theme.shape.field,
    ...theme.type.body,
    color: theme.colors.fg,
  },
  multiline: {
    minHeight: theme.space(24),
    paddingTop: theme.space(3) + theme.textDrop.md,
    paddingBottom: theme.space(3) - theme.textDrop.md,
    borderRadius: theme.shape.area,
    textAlignVertical: 'top',
  },
  search: {
    ...theme.material.search.rest,
    minHeight: theme.control.md,
    paddingLeft: theme.space(12),
    paddingRight: theme.space(4),
    borderRadius: theme.shape.search,
  },
  symbol: {
    position: 'absolute',
    top: 0,
    bottom: 0,
    left: theme.space(4.5),
    justifyContent: 'center',
  },
  focused: theme.material.well.focus,
  searchFocused: theme.material.search.focus,
}));
