import { type SFSymbol, SymbolView } from 'expo-symbols';
import { View } from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

import { type DiscHue, discHue } from '@/src/theme/discHues';

/**
 * A symbol on a circle of its own hue: section headers, rows, empty states.
 * Decorative: the text beside it says what it is.
 */
export function Disc(props: {
  symbol: SFSymbol;
  /** Defaults to the hue of the symbol's meaning (`discHues.ts`). */
  hue?: DiscHue;
  /**
   * A colour of the user's own (a journal's), instead of a hue. The symbol is then
   * in the text colour: many of those colours are too faint on their own tint.
   */
  color?: string;
  /** For an empty state. */
  large?: boolean;
}) {
  const { theme } = useUnistyles();
  const color = props.color ?? theme.clay.hues[props.hue ?? discHue(props.symbol)];
  return (
    // Hidden: the row's own label would begin with the symbol's name ("trash, Move to Trash").
    <View accessibilityElementsHidden style={[styles.disc, props.large && styles.large]}>
      <View style={[StyleSheet.absoluteFill, styles.tint, { backgroundColor: color }]} />
      <SymbolView
        name={props.symbol}
        tintColor={props.color === undefined ? color : theme.colors.fg}
        size={(props.large ? theme.disc.lg : theme.disc.md) / 2}
      />
    </View>
  );
}

const styles = StyleSheet.create((theme) => ({
  disc: {
    width: theme.disc.md,
    height: theme.disc.md,
    alignItems: 'center',
    justifyContent: 'center',
    overflow: 'hidden',
    borderRadius: theme.disc.md / 2,
  },
  large: {
    width: theme.disc.lg,
    height: theme.disc.lg,
    borderRadius: theme.disc.lg / 2,
  },
  tint: {
    opacity: theme.clay.discTint,
  },
}));
