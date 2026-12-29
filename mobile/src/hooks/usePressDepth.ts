import { useEffect } from 'react';
import { useLongPressGesture } from 'react-native-gesture-handler';
import { useSharedValue, withSequence, withSpring, withTiming } from 'react-native-reanimated';

import { useReduceMotion } from './useReduceMotion';

const DOWN_MS = 120;
const NEVER_MS = 3_600_000;
/** A little past rest and back: the "squish" of a slab let go. */
const SPRING = { mass: 1, stiffness: 420, damping: 18 };

/**
 * How far a slab is pressed: 0 at rest, 1 sunk, a little under 0 as it springs
 * back. Put `gesture` in a `GestureDetector` around the `Pressable`: it only
 * watches the touch, on the UI thread, so the slab gives way however busy JS is.
 * It is a long press that is never long enough, so it takes nothing from the
 * `Pressable` or from a scroll view, whose drag ends it and lets the slab go.
 * (Not a manual gesture: on iOS that one never ends when the finger lifts.)
 *
 * A slab that is `held` stays sunk, and a press lets it back there.
 */
export function usePressDepth(disabled: boolean | undefined, held = false) {
  const reduceMotion = useReduceMotion();
  const rest = held ? 1 : 0;
  const depth = useSharedValue(rest);

  // Also when it is there already: a release may be about to spring a key back that has just come on.
  useEffect(() => {
    depth.set(reduceMotion ? rest : withTiming(rest, { duration: DOWN_MS }));
  }, [rest]);

  const gesture = useLongPressGesture({
    enabled: !disabled,
    minDuration: NEVER_MS,
    // A finger may drift, as on the `Pressable`; leaving the slab lets it go.
    maxDistance: 1000,
    onBegin: () => {
      'worklet';
      depth.set(reduceMotion ? 1 : withTiming(1, { duration: DOWN_MS }));
    },
    onFinalize: () => {
      'worklet';
      if (reduceMotion) {
        depth.set(rest);
        return;
      }
      // A quick tap still goes all the way down first.
      const left = 1 - depth.get();
      depth.set(
        withSequence(
          withTiming(1, { duration: DOWN_MS * left }),
          rest === 1 ? withTiming(1, { duration: 0 }) : withSpring(0, SPRING),
        ),
      );
    },
  });
  return { depth, gesture };
}
