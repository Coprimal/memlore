import { type SFSymbol, SymbolView } from 'expo-symbols';

import { Slab } from './Slab';

import { useTheme } from '@/src/hooks/useTheme';

const SYMBOL_SIZE = { 40: 18, 48: 22, 64: 26 } as const;

/**
 * A button with an SF Symbol: round, or at 64 pt (a screen's floating action)
 * with a button's corners. 40 pt is for a row. `accent` is the screen's primary
 * action.
 */
export function IconButton(props: {
  symbol: SFSymbol;
  accessibilityLabel: string;
  onPress: () => void;
  testID?: string;
  variant?: 'control' | 'accent';
  size?: 40 | 48 | 64;
  /** On or off: a favourite. `tint` then colours its symbol. */
  selected?: boolean;
  tint?: string;
  disabled?: boolean;
}) {
  const { theme } = useTheme();
  const size = props.size ?? theme.control.icon;
  const slab = props.variant === 'accent' ? 'primary' : 'raised';
  return (
    <Slab
      variant={slab}
      small={size === 40}
      shape={size === 64 ? 'control' : 'chip'}
      testID={props.testID}
      accessibilityLabel={props.accessibilityLabel}
      accessibilityState={{ selected: props.selected, disabled: props.disabled }}
      disabled={props.disabled}
      // 40 pt, 44 pt to touch.
      hitSlop={size === 40 ? 4 : undefined}
      onPress={props.onPress}
      faceStyle={{ width: size, height: size }}
    >
      <SymbolView
        name={props.symbol}
        tintColor={props.tint ?? theme.material.slab[slab].label}
        size={SYMBOL_SIZE[size]}
      />
    </Slab>
  );
}
