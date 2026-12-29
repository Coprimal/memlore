import { useEffect } from 'react';
import { Pressable, StyleSheet as NativeStyleSheet, View } from 'react-native';
import Animated, { useAnimatedStyle, useSharedValue, withTiming } from 'react-native-reanimated';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

import { useReduceMotion } from '@/src/hooks/useReduceMotion';

const SLIDE_MS = 180;

/** A switch as a cream knob in a groove, with the props the app uses of React Native's `Switch`. */
export function ClaySwitch(props: {
  testID?: string;
  accessibilityLabel?: string;
  value: boolean;
  disabled?: boolean;
  onValueChange: (value: boolean) => void;
}) {
  const { theme } = useUnistyles();
  const reduceMotion = useReduceMotion();
  const target = props.value ? 1 : 0;
  const on = useSharedValue(target);

  useEffect(() => {
    on.set(reduceMotion ? target : withTiming(target, { duration: SLIDE_MS }));
  }, [target]);

  const travel = theme.space(6);
  const slide = useAnimatedStyle(() => ({ transform: [{ translateX: on.get() * travel }] }));
  const lit = useAnimatedStyle(() => ({ opacity: on.get() }));

  return (
    <Pressable
      testID={props.testID}
      accessibilityRole="switch"
      accessibilityLabel={props.accessibilityLabel}
      accessibilityState={{ checked: props.value, disabled: props.disabled }}
      disabled={props.disabled}
      // 34 pt high, 44 pt to touch.
      hitSlop={5}
      onPress={() => props.onValueChange(!props.value)}
      style={[styles.track, props.disabled && styles.disabled]}
    >
      <Animated.View pointerEvents="none" style={[layers.fill, lit]}>
        {/* From the live theme, as in `Slab`. */}
        <View style={[styles.trackOn, theme.clay.trackOn]} />
      </Animated.View>
      <Animated.View pointerEvents="none" style={slide}>
        <View style={[styles.lip, theme.clay.thumb.lip]} />
        <Animated.View style={[layers.fill, lit]}>
          <View style={[styles.lip, theme.clay.thumb.lipOn]} />
        </Animated.View>
        <View style={[styles.knob, theme.clay.thumb.face]} />
      </Animated.View>
    </Pressable>
  );
}

const layers = NativeStyleSheet.create({
  fill: { ...NativeStyleSheet.absoluteFill },
});

const styles = StyleSheet.create((theme) => {
  const knob = theme.space(6.5);
  return {
    track: {
      ...theme.clay.track,
      width: theme.space(14.5),
      height: theme.space(8.5),
      paddingTop: theme.space(0.75),
      paddingHorizontal: theme.space(1),
      borderRadius: theme.shape.chip,
    },
    trackOn: {
      flex: 1,
      borderRadius: theme.shape.chip,
    },
    disabled: {
      opacity: 0.48,
    },
    lip: {
      position: 'absolute',
      top: theme.rise.sm,
      left: 0,
      width: knob,
      height: knob,
      borderRadius: theme.shape.chip,
    },
    knob: {
      width: knob,
      height: knob,
      borderRadius: theme.shape.chip,
    },
  };
});
