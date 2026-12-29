import { type SFSymbol, SymbolView } from 'expo-symbols';
import { View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { useTheme } from '@/src/hooks/useTheme';
import { type DiscHue, discHue } from '@/src/theme/discHues';

/**
 * A symbol on its own hue, in the skin's way (a filled squircle, a tinted circle, bare):
 * section headers, rows, empty states.
 * Decorative: the text beside it says what it is.
 */
export function Disc(props: {
  symbol: SFSymbol;
  /** Defaults to the hue of the symbol's meaning (`discHues.ts`). */
  hue?: DiscHue;
  /**
   * A colour of the user's own (a journal's), instead of a hue: always a tint, with the
   * symbol in the text colour. Many of those colours are too faint for a symbol on them.
   */
  color?: string;
  /** For an empty state. */
  large?: boolean;
}) {
  const { theme } = useTheme();
  const { discs, ownTint } = theme.material;
  const { base, ink } = discs[props.hue ?? discHue(props.symbol)];
  return (
    // Hidden: the row's own label would begin with the symbol's name ("trash, Move to Trash").
    <View accessibilityElementsHidden style={[styles.disc, props.large && styles.large]}>
      <View
        style={[
          StyleSheet.absoluteFill,
          styles.base,
          props.large && styles.baseLarge,
          props.color === undefined ? base : { backgroundColor: props.color, opacity: ownTint },
        ]}
      />
      <SymbolView
        name={props.symbol}
        tintColor={props.color === undefined ? ink : theme.colors.fg}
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
  },
  large: {
    width: theme.disc.lg,
    height: theme.disc.lg,
  },
  base: {
    borderRadius: theme.shape.disc,
  },
  // The same corner at the larger size.
  baseLarge: {
    borderRadius: (theme.shape.disc * theme.disc.lg) / theme.disc.md,
  },
}));
