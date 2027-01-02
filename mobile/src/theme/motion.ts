import { LayoutAnimation } from 'react-native';
import {
  cubicBezier,
  Easing,
  FadeIn,
  Keyframe,
  ReduceMotion,
  type WithSpringConfig,
  type WithTimingConfig,
} from 'react-native-reanimated';

/**
 * The durations, curves and springs of every animation: a component takes them from here and
 * never writes a number of its own.
 *
 * Reduce Motion: a fade stays (`ReduceMotion.Never`: Reanimated's default would drop it too),
 * whatever moves or scales goes.
 *
 * No `exiting` anywhere: Reanimated keeps the whole tree around a view that is exiting, so an
 * entry hidden by a lock would stay on the screen for its length. What fades away stays
 * mounted by its own state instead (`ui/FadeAway`), and goes at once with its screen.
 */

/** A slab going down under the finger. */
export const PRESS_MS = 120;
/** One step of the sound level, which a recording shows all the time. */
export const METER_MS = 120;
/** A fade: also the most for what is seen a hundred times a day. */
export const FADE_MS = 150;
/** A small change of state: a thumb, a knob, a check mark. */
export const STATE_MS = 180;
/** The app fading in on unlock. */
const UNLOCK_MS = 220;
/** The rows under one that left, closing its gap. */
const GAP_MS = 220;
/** The app changing its skin: covered, then uncovered in the new one (180 ms in all). */
const SKIN_COVER_MS = 70;
const SKIN_UNCOVER_MS = 110;

/** For what arrives or answers. */
export const EASE_OUT = Easing.bezier(0.23, 1, 0.32, 1);
/** For what moves from one place on the screen to another. */
export const EASE_IN_OUT = Easing.bezier(0.77, 0, 0.175, 1);

export const FADE: WithTimingConfig = {
  duration: FADE_MS,
  easing: EASE_OUT,
  reduceMotion: ReduceMotion.Never,
};
export const SKIN_COVER: WithTimingConfig = { ...FADE, duration: SKIN_COVER_MS };
export const SKIN_UNCOVER: WithTimingConfig = { ...FADE, duration: SKIN_UNCOVER_MS };
export const PRESS: WithTimingConfig = { duration: PRESS_MS, easing: EASE_OUT };
export const METER: WithTimingConfig = { duration: METER_MS, easing: EASE_OUT };
export const STATE: WithTimingConfig = { duration: STATE_MS, easing: EASE_OUT };
export const SLIDE: WithTimingConfig = { duration: STATE_MS, easing: EASE_IN_OUT };

/**
 * A sheet, opened, closed or let go. It does not bounce, even from a flick: past its place it
 * would show a gap under it, at the bottom of the screen.
 */
export const SHEET = {
  duration: 300,
  dampingRatio: 1,
  overshootClamping: true,
} satisfies WithSpringConfig;
/** A little past rest and back: the "squish" of a slab let go. */
export const PRESS_SPRING: WithSpringConfig = { mass: 1, stiffness: 420, damping: 18 };
/** A swipe's symbol as the drag arms it. */
export const POP_SPRING: WithSpringConfig = { duration: 250, dampingRatio: 0.6 };

/** `entering` of what comes up where there was nothing. Never on a row of a virtualised list. */
export const FADE_IN = FadeIn.duration(FADE_MS).easing(EASE_OUT).reduceMotion(ReduceMotion.Never);
/** `entering` of the app's tree at an unlock. */
export const UNLOCK_IN = FadeIn.duration(UNLOCK_MS).easing(EASE_OUT).reduceMotion(ReduceMotion.Never);
/** `entering` of a mark (a check mark, a star). With Reduce Motion use `FADE_IN`. */
export const MARK_IN = new Keyframe({
  0: { opacity: 0, transform: [{ scale: 0.8 }] },
  100: { opacity: 1, transform: [{ scale: 1 }], easing: EASE_OUT },
}).duration(STATE_MS);

/** Style of an `Animated.View` whose `opacity` follows a state. */
export const OPACITY_TRANSITION = {
  transitionProperty: 'opacity',
  transitionDuration: FADE_MS,
  transitionTimingFunction: cubicBezier(0.23, 1, 0.32, 1),
} as const;

/**
 * Call it right before the change that takes a row off a list: the rows under it glide up,
 * natively, instead of jumping. It has only an `update`, as `KeyboardAvoidingView`'s: with a
 * `delete` the row would stay mounted for its length (see above).
 */
export function closeGap(reduceMotion: boolean) {
  if (reduceMotion) return;
  LayoutAnimation.configureNext({
    duration: GAP_MS,
    update: { type: LayoutAnimation.Types.easeInEaseOut },
  });
}
