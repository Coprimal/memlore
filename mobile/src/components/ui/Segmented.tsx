import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import {
  Pressable,
  StyleSheet as NativeStyleSheet,
  Text,
  View,
  type ViewInstance,
} from 'react-native';
import Animated, {
  LayoutAnimationConfig,
  useAnimatedStyle,
  useSharedValue,
  withTiming,
} from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import { CONTROL_TEXT_CAP } from '@/src/hooks/useLargeText';
import { useReduceMotion } from '@/src/hooks/useReduceMotion';
import { useTheme } from '@/src/hooks/useTheme';
import { FADE_IN, SLIDE } from '@/src/theme/motion';

export type ChoiceOption<T> = {
  value: T;
  label: string;
  /** What VoiceOver says for a shortened label ("5m"). */
  spoken?: string;
  testID: string;
};

/**
 * A track with a thumb that slides to the selected option. All
 * segments are as wide; `onTooWide` says, before anything is drawn, that a
 * label does not fit its own. Use `PillGroup`, which has the answer to that.
 */
export function Segmented<T extends number>(props: {
  options: readonly ChoiceOption<T>[];
  selected: T | null;
  /** Each option's hint. */
  label?: string;
  disabled?: boolean;
  onSelect: (value: T) => void;
  onTooWide: () => void;
}) {
  const { theme } = useTheme();
  const reduceMotion = useReduceMotion();
  const index = props.options.findIndex(({ value }) => value === props.selected);
  const position = useSharedValue(index);
  const row = useRef<ViewInstance>(null);
  const widestLabel = useRef<ViewInstance>(null);
  const [measured, setMeasured] = useState(false);

  // How wide the labels want to be, from a copy of them that no segment squeezes.
  useLayoutEffect(() => {
    const available = row.current?.getBoundingClientRect().width ?? 0;
    const widest = widestLabel.current?.getBoundingClientRect().width ?? 0;
    if (widest > available / props.options.length) props.onTooWide();
    setMeasured(true);
  }, []);

  useEffect(() => {
    if (index < 0) return;
    // From nothing selected there is nowhere to slide from.
    const jumps = reduceMotion || position.get() < 0;
    position.set(jumps ? index : withTiming(index, SLIDE));
  }, [index]);

  const slide = useAnimatedStyle(() => ({
    transform: [{ translateX: `${position.get() * 100}%` }],
  }));

  return (
    <View style={styles.track}>
      <View ref={row} style={styles.row}>
        {measured ? null : (
          <View accessibilityElementsHidden pointerEvents="none" style={styles.unsqueezed}>
            <View ref={widestLabel} style={styles.segmentText}>
              {props.options.map(({ value, label }) => (
                <Text
                  key={value}
                  style={styles.label}
                  maxFontSizeMultiplier={CONTROL_TEXT_CAP}
                >
                  {label}
                </Text>
              ))}
            </View>
          </View>
        )}
        {/* The thumb fades in when a first option is chosen, not with the control. */}
        <LayoutAnimationConfig skipEntering>
          {index < 0 ? null : (
            <Animated.View
              pointerEvents="none"
              entering={FADE_IN}
              style={[layers.thumb, { width: `${100 / props.options.length}%` }, slide]}
            >
              {/* From the live theme, as in `Slab`. */}
              <View style={[styles.lip, theme.material.segmented.thumbLip]} />
              <View style={[styles.face, theme.material.segmented.thumb]} />
            </Animated.View>
          )}
        </LayoutAnimationConfig>
        {props.options.map(({ value, label, spoken, testID }) => {
          const selected = value === props.selected;
          return (
            <Pressable
              key={value}
              testID={testID}
              accessibilityRole="radio"
              accessibilityLabel={spoken}
              accessibilityHint={props.label}
              // `selected` is a trait on iOS, which the flows read; `checked` too would say it twice.
              accessibilityState={{ selected, disabled: props.disabled }}
              // The groove's edge is part of the segment.
              hitSlop={{ top: 4, bottom: 4 }}
              onPress={() => props.onSelect(value)}
              style={styles.segment}
            >
              <Text
                style={[styles.label, selected && styles.selected]}
                maxFontSizeMultiplier={CONTROL_TEXT_CAP}
                numberOfLines={1}
              >
                {label}
              </Text>
            </Pressable>
          );
        })}
      </View>
    </View>
  );
}

const layers = NativeStyleSheet.create({
  thumb: { position: 'absolute', top: 0, bottom: 0, left: 0 },
});

const styles = StyleSheet.create((theme) => ({
  track: {
    ...theme.material.segmented.track,
    padding: theme.space(1),
    borderRadius: theme.shape.chip,
  },
  row: {
    flexDirection: 'row',
  },
  // Wider than any label.
  unsqueezed: {
    position: 'absolute',
    width: theme.space(200),
    alignItems: 'flex-start',
    opacity: 0,
  },
  segmentText: {
    paddingHorizontal: theme.space(1.5),
  },
  segment: {
    flex: 1,
    alignItems: 'center',
    justifyContent: 'center',
    minHeight: theme.control.sm + theme.rise.sm,
    paddingBottom: theme.rise.sm,
  },
  label: {
    ...theme.type.buttonSmall,
    top: theme.textDrop.md,
    color: theme.material.segmented.label,
  },
  selected: {
    color: theme.material.segmented.selected,
  },
  lip: {
    position: 'absolute',
    top: theme.rise.sm,
    bottom: 0,
    left: 0,
    right: 0,
    borderRadius: theme.shape.chip,
  },
  face: {
    flex: 1,
    marginBottom: theme.rise.sm,
    borderRadius: theme.shape.chip,
  },
}));
