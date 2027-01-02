import { useEffect } from 'react';
import { StyleSheet as NativeStyleSheet, View } from 'react-native';
import Animated, {
  type SharedValue,
  useAnimatedStyle,
  useFrameCallback,
  useSharedValue,
  withTiming,
} from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import { useReduceMotion } from '@/src/hooks/useReduceMotion';
import { useTheme } from '@/src/hooks/useTheme';
import { t } from '@/src/i18n';
import { METER, METER_MS } from '@/src/theme/motion';

const BARS = Array.from({ length: 24 }, (_, i) => i);
/** A bar with no sound: as high as it is wide, about. */
const REST = 0.1;
/** Every bar with Reduce Motion. */
const STILL = 0.5;

/**
 * The last moments of a recording's sound, the newest on the right. `level` (0 to 1) is read on
 * the UI thread, so nothing renders while it moves. Not `running`, it stands as it is. With
 * Reduce Motion it never moves: what stands beside it must say the state in words.
 */
export function LevelMeter({ level, running }: { level: SharedValue<number>; running: boolean }) {
  const reduceMotion = useReduceMotion();
  const moves = running && !reduceMotion;
  const history = useSharedValue<number[]>(BARS.map(() => 0));
  const steppedAt = useSharedValue(0);

  // By time and not by a change of `level`, which stays 0 in a quiet room: the last sound would
  // then stand still. One step takes as long as the bars need for it.
  const clock = useFrameCallback(({ timestamp }) => {
    'worklet';
    if (timestamp - steppedAt.get() < METER_MS) return;
    steppedAt.set(timestamp);
    history.set([...history.get().slice(1), level.get()]);
  }, false);
  useEffect(() => {
    clock.setActive(moves);
  }, [clock, moves]);

  return (
    <View accessible accessibilityLabel={t('editor:voice_memo.level_aria')} style={styles.meter}>
      {BARS.map((index) => (
        <Bar key={index} index={index} history={history} still={reduceMotion} />
      ))}
    </View>
  );
}

function Bar(props: { index: number; history: SharedValue<number[]>; still: boolean }) {
  const { theme } = useTheme();
  const { index, history, still } = props;
  const stretch = useAnimatedStyle(() => ({
    transform: [
      { scaleY: still ? STILL : withTiming(Math.max(REST, history.get()[index] ?? 0), METER) },
    ],
  }));
  return (
    <View style={styles.slot}>
      <Animated.View style={[layers.fill, stretch]}>
        {/* From the live theme, as in `Slab`. */}
        <View style={[styles.bar, theme.material.toggle.trackOn]} />
      </Animated.View>
    </View>
  );
}

const layers = NativeStyleSheet.create({
  fill: { ...NativeStyleSheet.absoluteFill },
});

const styles = StyleSheet.create((theme) => ({
  meter: {
    flexDirection: 'row',
    justifyContent: 'space-between',
    height: theme.space(14),
  },
  slot: {
    ...theme.material.toggle.track,
    width: theme.space(1.5),
    borderRadius: theme.shape.chip,
  },
  bar: {
    flex: 1,
    borderRadius: theme.shape.chip,
  },
}));
