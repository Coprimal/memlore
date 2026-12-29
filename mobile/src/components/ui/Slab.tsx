import type { ReactNode } from 'react';
import {
  Pressable,
  type PressableProps,
  type StyleProp,
  StyleSheet,
  View,
  type ViewStyle,
} from 'react-native';
import { GestureDetector } from 'react-native-gesture-handler';
import Animated, { useAnimatedStyle } from 'react-native-reanimated';
import { useUnistyles } from 'react-native-unistyles';

import { usePressDepth } from '@/src/hooks/usePressDepth';

export type SlabVariant = 'primary' | 'secondary' | 'danger' | 'outline' | 'toggled' | 'ghost';

/**
 * The raised clay control every button and chip is made of: a face over its
 * lip, which the press pushes down onto it. The lip is part of the control's
 * box (`rise` under the face), so a press moves nothing around it. `ghost` is
 * flat: it has no lip and shows a sunk face only while it is pressed.
 * `toggled` is a key that stays down.
 *
 * The lip is a view and not an unblurred shadow of the face: iOS leaves a pale
 * hairline between a view and its shadow along the corners.
 *
 * `style` places the control (margins, `flex`, `alignSelf`), `faceStyle` lays
 * out what is on it (height, padding, row). The label's colour is
 * `theme.clay.slab[variant].label`.
 */
export function Slab({
  variant,
  small,
  shape = 'control',
  style,
  faceStyle,
  children,
  ...props
}: Omit<PressableProps, 'style' | 'children'> & {
  variant: SlabVariant;
  /** A lower lip, for chips and compact buttons. */
  small?: boolean;
  /** `chip` is a full pill (and a circle when square). */
  shape?: 'control' | 'chip';
  style?: StyleProp<ViewStyle>;
  faceStyle?: StyleProp<ViewStyle>;
  children?: ReactNode;
}) {
  const { theme } = useUnistyles();
  const rise = variant === 'ghost' ? 0 : small ? theme.rise.sm : theme.rise.md;
  const { depth, gesture } = usePressDepth(props.disabled ?? false, variant === 'toggled');
  const sink = useAnimatedStyle(() => ({ transform: [{ translateY: depth.get() * rise }] }));
  const restShade = useAnimatedStyle(() => ({ opacity: 1 - depth.get() }));
  const pressShade = useAnimatedStyle(() => ({ opacity: depth.get() }));
  const material = theme.clay.slab[variant];
  const corner = { borderRadius: theme.shape[shape] };

  return (
    <GestureDetector gesture={gesture}>
      <Pressable
        accessibilityRole="button"
        {...props}
        style={[layers.slab, { paddingBottom: rise }, props.disabled && layers.disabled, style]}
      >
        {'lip' in material ? (
          <>
            <Animated.View pointerEvents="none" style={[layers.fill, { bottom: rise }, restShade]}>
              <View
                style={[layers.fill, corner, small ? theme.clay.ambientSmall : theme.clay.ambient]}
              />
            </Animated.View>
            <Animated.View pointerEvents="none" style={[layers.fill, { top: rise }, pressShade]}>
              <View style={[layers.fill, corner, theme.clay.ambientPressed]} />
            </Animated.View>
            <View pointerEvents="none" style={[layers.fill, { top: rise }, corner, material.lip]} />
          </>
        ) : null}
        <Animated.View pointerEvents="none" style={[layers.fill, { bottom: rise }, sink]}>
          {'face' in material ? <View style={[layers.fill, corner, material.face]} /> : null}
          <Animated.View style={[layers.fill, pressShade]}>
            <View style={[layers.fill, corner, material.pressed]} />
          </Animated.View>
        </Animated.View>
        <Animated.View style={sink}>
          <View style={[layers.content, faceStyle]}>{children}</View>
        </Animated.View>
      </Pressable>
    </GestureDetector>
  );
}

// The materials come from the live theme and not from a stylesheet: Unistyles
// does not repaint what is under an animated view when the phone goes dark.
//
// Only the content has a size; what is under it fills the slab. Nothing grows:
// in a wrapping row, Yoga stretches what grows to the height of the row.
const layers = StyleSheet.create({
  slab: {
    justifyContent: 'center',
  },
  disabled: {
    opacity: 0.48,
  },
  fill: { ...StyleSheet.absoluteFill },
  content: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'center',
  },
});
