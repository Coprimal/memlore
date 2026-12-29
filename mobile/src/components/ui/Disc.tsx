import { type SFSymbol, SymbolView } from 'expo-symbols';
import { View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { useTheme } from '@/src/hooks/useTheme';
import { type DiscHue, discHue } from '@/src/theme/discHues';

/**
 * A symbol on its own hue, in the skin's way (a full colour in a squircle, or in a circle that glows):
 * section headers, rows, empty states.
 * Decorative: the text beside it says what it is.
 */
export function Disc(props: {
  symbol: SFSymbol;
  /** Defaults to the hue of the symbol's meaning (`discHues.ts`). */
  hue?: DiscHue;
  /**
   * A colour of the user's own (a journal's, `#rrggbb`), instead of a hue. Any colour can be
   * one: the skin picks a symbol's colour that shows on it.
   */
  color?: string;
  /** For an empty state. */
  large?: boolean;
}) {
  const { theme } = useTheme();
  const { discs, ownDisc } = theme.material;
  const { base, ink } =
    props.color === undefined ? discs[props.hue ?? discHue(props.symbol)] : ownDisc(props.color);
  return (
    // Hidden: the row's own label would begin with the symbol's name ("trash, Move to Trash").
    <View accessibilityElementsHidden style={[styles.disc, props.large && styles.large]}>
      <View style={[StyleSheet.absoluteFill, styles.base, props.large && styles.baseLarge, base]} />
      <SymbolView
        name={props.symbol}
        tintColor={ink}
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
