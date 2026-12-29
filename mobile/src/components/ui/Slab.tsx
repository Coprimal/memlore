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

import { usePressDepth } from '@/src/hooks/usePressDepth';
import { useTheme } from '@/src/hooks/useTheme';
import type { SlabVariant } from '@/src/theme/unistyles';

/**
 * The control every button and chip is made of. In clay it is raised: a face
 * over its lip, which the press pushes down onto it. The lip is part of the
 * control's box (`rise` under the face), so a press moves nothing around it. A
 * flat one, a skin's or `ghost`, has no lip: it shows another face while it is
 * pressed, and shrinks a little where the skin says so. `toggled` is a key that
 * stays down.
 *
 * The lip is a view and not an unblurred shadow of the face: iOS leaves a pale
 * hairline between a view and its shadow along the corners.
 *
 * `style` places the control (margins, `flex`, `alignSelf`), `faceStyle` lays
 * out what is on it (height, padding, row). The label's colour is
 * `theme.material.slab[variant].label`.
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
  /** `chip` is a full pill (and a circle when square), `area` for one taller than a line. */
  shape?: 'control' | 'chip' | 'area';
  style?: StyleProp<ViewStyle>;
  faceStyle?: StyleProp<ViewStyle>;
  children?: ReactNode;
}) {
  const { theme } = useTheme();
  const material = theme.material.slab[variant];
  const rise = material.lip === null ? 0 : small ? theme.rise.sm : theme.rise.md;
  // A key that is held down keeps its size.
  const shrink = variant === 'toggled' ? 0 : 1 - theme.material.pressScale;
  const { depth, gesture } = usePressDepth(props.disabled ?? false, variant === 'toggled');
  const sink = useAnimatedStyle(() => ({
    transform: [{ translateY: depth.get() * rise }, { scale: 1 - depth.get() * shrink }],
  }));
  const restShade = useAnimatedStyle(() => ({ opacity: 1 - depth.get() }));
  const pressShade = useAnimatedStyle(() => ({ opacity: depth.get() }));
  const corner = { borderRadius: theme.shape[shape] };

  return (
    <GestureDetector gesture={gesture}>
      <Pressable
        accessibilityRole="button"
        {...props}
        style={[layers.slab, { paddingBottom: rise }, props.disabled && layers.disabled, style]}
      >
        {material.lip ? (
          <>
            <Animated.View pointerEvents="none" style={[layers.fill, { bottom: rise }, restShade]}>
              <View
                style={[
                  layers.fill,
                  corner,
                  small ? theme.material.ambientSmall : theme.material.ambient,
                ]}
              />
            </Animated.View>
            <Animated.View pointerEvents="none" style={[layers.fill, { top: rise }, pressShade]}>
              <View style={[layers.fill, corner, theme.material.ambientPressed]} />
            </Animated.View>
            <View pointerEvents="none" style={[layers.fill, { top: rise }, corner, material.lip]} />
          </>
        ) : null}
        <Animated.View pointerEvents="none" style={[layers.fill, { bottom: rise }, sink]}>
          <View style={[layers.fill, corner, material.face]} />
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
