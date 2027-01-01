import { useEffect, useRef } from 'react';
import { ActivityIndicator, Animated } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { useReduceMotion } from '@/src/hooks/useReduceMotion';
import { useTheme } from '@/src/hooks/useTheme';
import { FADE_MS } from '@/src/theme/motion';

/** A spinner that fades in once `visible` turns true; with Reduce Motion it is there at once. */
export function FadeIn({ visible }: { visible: boolean }) {
  const { theme } = useTheme();
  const reduceMotion = useReduceMotion();
  const opacity = useRef(new Animated.Value(0)).current;
  useEffect(() => {
    if (!visible) {
      opacity.setValue(0);
      return;
    }
    if (reduceMotion) {
      opacity.setValue(1);
      return;
    }
    const fade = Animated.timing(opacity, { toValue: 1, duration: FADE_MS, useNativeDriver: true });
    fade.start();
    return () => fade.stop();
  }, [visible, opacity, reduceMotion]);
  if (!visible) return null;
  return (
    <Animated.View style={[styles.spinner, { opacity }]}>
      <ActivityIndicator color={theme.colors.fgMuted} />
    </Animated.View>
  );
}

const styles = StyleSheet.create((theme) => ({
  spinner: {
    paddingVertical: theme.space(6),
    alignItems: 'center',
  },
}));
