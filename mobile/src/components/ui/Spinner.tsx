import { ActivityIndicator, type ColorValue } from 'react-native';
import Animated from 'react-native-reanimated';

import { useTheme } from '@/src/hooks/useTheme';
import { FADE_IN } from '@/src/theme/motion';

/** A spinner that fades in as it mounts: mount it once the wait is long enough (`useDelayed`). */
export function Spinner(props: { testID?: string; color?: ColorValue }) {
  const { theme } = useTheme();
  return (
    <Animated.View testID={props.testID} entering={FADE_IN}>
      <ActivityIndicator color={props.color ?? theme.colors.fgMuted} />
    </Animated.View>
  );
}
