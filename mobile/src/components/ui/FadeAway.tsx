import { type ReactNode, useEffect, useState } from 'react';
import { StyleSheet } from 'react-native';
import Animated from 'react-native-reanimated';

import { FADE_MS, OPACITY_TRANSITION } from '@/src/theme/motion';

/**
 * Lies over its parent while `visible`, then fades away and unmounts. It takes no touch once
 * it is leaving. It shows at once, and goes at once with its screen (no `exiting`: see
 * `theme/motion.ts`).
 */
export function FadeAway({ visible, children }: { visible: boolean; children: ReactNode }) {
  const [gone, setGone] = useState(!visible);
  useEffect(() => {
    if (visible) {
      setGone(false);
      return;
    }
    const timer = setTimeout(() => setGone(true), FADE_MS);
    return () => clearTimeout(timer);
  }, [visible]);
  if (!visible && gone) return null;
  return (
    <Animated.View
      pointerEvents={visible ? 'auto' : 'none'}
      style={[StyleSheet.absoluteFill, OPACITY_TRANSITION, { opacity: visible ? 1 : 0 }]}
    >
      {children}
    </Animated.View>
  );
}
