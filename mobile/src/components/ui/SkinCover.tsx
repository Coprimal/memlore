import { useEffect, useState } from 'react';
import { StyleSheet } from 'react-native';
import Animated, { useAnimatedStyle, useSharedValue, withTiming } from 'react-native-reanimated';
import { scheduleOnRN } from 'react-native-worklets';

import { registerSkinFade } from '@/src/hooks/useSkin';
import { useTheme } from '@/src/hooks/useTheme';
import { SKIN_COVER, SKIN_UNCOVER } from '@/src/theme/motion';

/**
 * What a change of skin happens under: the page's colour, over the whole app. The old look fades
 * into it, the theme is swapped, and the new one fades in once it is drawn. It holds nothing of
 * the screens (no `exiting`, no snapshot), so a lock that lands in it has nothing to leave up.
 * Rendered once, last in the root layout; it takes no touch.
 */
export function SkinCover() {
  const { theme } = useTheme();
  const cover = useSharedValue(0);
  const [swaps, setSwaps] = useState(0);

  useEffect(
    () =>
      registerSkinFade((swap) => {
        // In one render with the new theme's.
        const turn = () => {
          swap();
          setSwaps((count) => count + 1);
        };
        // Also when a second choice cuts it short: the swaps keep their order, so the last wins.
        cover.set(withTiming(1, SKIN_COVER, () => scheduleOnRN(turn)));
      }),
    [],
  );
  useEffect(() => {
    if (swaps > 0) cover.set(withTiming(0, SKIN_UNCOVER));
  }, [swaps]);

  const covering = useAnimatedStyle(() => ({ opacity: cover.get() }));
  return (
    <Animated.View
      pointerEvents="none"
      style={[StyleSheet.absoluteFill, { backgroundColor: theme.colors.page }, covering]}
    />
  );
}
