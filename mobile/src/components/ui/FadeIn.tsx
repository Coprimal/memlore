import { useEffect, useRef } from 'react';
import { ActivityIndicator, Animated } from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

/** A spinner that fades in once `visible` turns true. */
export function FadeIn({ visible }: { visible: boolean }) {
  const { theme } = useUnistyles();
  const opacity = useRef(new Animated.Value(0)).current;
  useEffect(() => {
    if (!visible) {
      opacity.setValue(0);
      return;
    }
    const fade = Animated.timing(opacity, { toValue: 1, duration: 200, useNativeDriver: true });
    fade.start();
    return () => fade.stop();
  }, [visible, opacity]);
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
