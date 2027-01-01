import { type SFSymbol, SymbolView } from 'expo-symbols';
import { Text, useWindowDimensions, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { Slab } from '@/src/components/ui/Slab';
import { CONTROL_TEXT_CAP, useLargeText } from '@/src/hooks/useLargeText';
import { useTheme } from '@/src/hooks/useTheme';

type Props = {
  testID: string;
  label: string;
  /** Said instead of `label`, where several buttons show the same one. */
  accessibilityLabel?: string;
  /** `lg` is a form's main button, `sm` fits a list row or a header. */
  size?: 'sm' | 'md' | 'lg';
  symbol?: SFSymbol;
  disabled?: boolean;
  onPress: () => void;
} & (
  | { variant?: 'primary' | 'danger' | 'ghost'; onPage?: never }
  // Only these: another one's label is made for its own face.
  | { variant: 'secondary' | 'caution'; onPage?: boolean }
);

/**
 * The app's one text button. `ghost` is flat, for what leaves a
 * screen or stands beside a stronger button. `danger` is for the one action of
 * a screen that cannot be undone; the others that take something away are
 * `caution`, the plain button with a red `symbol`. A plain button that stands on
 * the page itself and not in a card is `onPage`: a wash hardly shows there.
 */
export function ActionButton(props: Props) {
  const { theme } = useTheme();
  const large = useLargeText();
  const { fontScale } = useWindowDimensions();
  const variant = props.variant ?? 'primary';
  const slab = variant === 'caution' ? 'secondary' : variant;
  // On Clay dark, red is under 4.5:1 on the slab: the symbol only.
  const label = variant === 'caution' ? theme.colors.fg : theme.material.slab[slab].label;
  const size = props.size ?? 'md';
  const small = size === 'sm';
  const symbolScale = large ? Math.min(fontScale, CONTROL_TEXT_CAP) : 1;
  return (
    <Slab
      variant={props.onPage ? 'raised' : slab}
      small={small}
      testID={props.testID}
      accessibilityLabel={props.accessibilityLabel ?? props.label}
      accessibilityState={{ disabled: props.disabled }}
      disabled={props.disabled}
      // 40 pt when small, 44 pt to touch.
      hitSlop={small ? 4 : undefined}
      onPress={props.onPress}
      faceStyle={[styles.face, styles[size]]}
    >
      <View
        style={[
          styles.content,
          small && styles.contentSmall,
          large && props.symbol && styles.contentStacked,
        ]}
      >
        {props.symbol ? (
          <SymbolView
            name={props.symbol}
            tintColor={variant === 'caution' ? theme.colors.dangerText : label}
            size={(small ? theme.symbol.sm : theme.symbol.md) * symbolScale}
          />
        ) : null}
        <Text style={[styles.label, small && styles.labelSmall, { color: label }]}>
          {props.label}
        </Text>
      </View>
    </Slab>
  );
}

const styles = StyleSheet.create((theme) => ({
  face: {
    paddingVertical: theme.space(2),
    paddingHorizontal: theme.space(5),
  },
  sm: {
    minHeight: theme.control.sm,
    paddingHorizontal: theme.space(4),
  },
  md: {
    minHeight: theme.control.md,
  },
  lg: {
    minHeight: theme.control.lg,
  },
  content: {
    flexShrink: 1,
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(2),
  },
  contentSmall: {
    gap: theme.space(1.5),
  },
  // Large text: beside a label that wraps, the symbol would stand alone at the far left.
  contentStacked: {
    flexDirection: 'column',
  },
  label: {
    flexShrink: 1,
    textAlign: 'center',
    ...theme.type.button,
    top: theme.textDrop.md,
  },
  labelSmall: {
    ...theme.type.buttonSmall,
  },
}));
