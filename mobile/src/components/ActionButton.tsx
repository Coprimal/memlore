import { type SFSymbol, SymbolView } from 'expo-symbols';
import { ActivityIndicator, Text, View } from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

import { Slab } from '@/src/components/ui/Slab';

/**
 * The app's one text button: a clay slab. `ghost` is flat, for what leaves a
 * screen or stands beside a stronger button. `danger` is for the one action of
 * a screen that cannot be undone; the others that take something away are
 * `caution`, the plain slab with a red `symbol`.
 */
export function ActionButton(props: {
  testID: string;
  label: string;
  variant?: 'primary' | 'secondary' | 'danger' | 'caution' | 'ghost';
  /** `lg` is a form's main button, `sm` fits a list row or a header. */
  size?: 'sm' | 'md' | 'lg';
  /** The same as `size="sm"`. */
  compact?: boolean;
  symbol?: SFSymbol;
  /** A spinner in place of the label, which keeps its width; not pressable. */
  loading?: boolean;
  disabled?: boolean;
  onPress: () => void;
}) {
  const { theme } = useUnistyles();
  const variant = props.variant ?? 'primary';
  const slab = variant === 'caution' ? 'secondary' : variant;
  // On Clay dark, red is under 4.5:1 on the slab: the symbol only.
  const label = variant === 'caution' ? theme.colors.fg : theme.clay.slab[slab].label;
  const size = props.compact ? 'sm' : (props.size ?? 'md');
  const small = size === 'sm';
  return (
    <Slab
      variant={slab}
      small={small}
      testID={props.testID}
      accessibilityLabel={props.label}
      accessibilityState={{ disabled: props.disabled || props.loading, busy: props.loading }}
      disabled={props.disabled}
      // 40 pt when small, 44 pt to touch.
      hitSlop={small ? 4 : undefined}
      onPress={props.loading ? undefined : props.onPress}
      faceStyle={[styles.face, styles[size]]}
    >
      <View style={[styles.content, small && styles.contentSmall, props.loading && styles.hidden]}>
        {props.symbol ? (
          <SymbolView
            name={props.symbol}
            tintColor={variant === 'caution' ? theme.colors.dangerText : label}
            size={small ? theme.symbol.sm : theme.symbol.md}
          />
        ) : null}
        <Text style={[styles.label, small && styles.labelSmall, { color: label }]}>
          {props.label}
        </Text>
      </View>
      {props.loading ? (
        <View style={[StyleSheet.absoluteFill, styles.spinner]}>
          <ActivityIndicator color={label} />
        </View>
      ) : null}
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
  hidden: {
    opacity: 0,
  },
  spinner: {
    alignItems: 'center',
    justifyContent: 'center',
  },
  label: {
    flexShrink: 1,
    textAlign: 'center',
    ...theme.type.button,
    // Baloo 2 sits about 2 pt high in its line.
    top: theme.space(0.5),
  },
  labelSmall: {
    ...theme.type.buttonSmall,
  },
}));
