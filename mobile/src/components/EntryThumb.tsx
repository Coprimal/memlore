import { SymbolView } from 'expo-symbols';
import { useRef } from 'react';
import { Animated, Image, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { useTheme } from '@/src/hooks/useTheme';
import type { EntryThumb as Thumb } from '@/src/lib/thumbCache';
import { FADE_MS } from '@/src/theme/motion';

/** Thumbnails that have faded in once: a row scrolled back shows its own at once. */
const shown = new WeakSet<Thumb>();

/**
 * A list row's picture, at its right edge: absolute and never taller than the
 * row, so its arrival cannot change the row's height. No label, so the row
 * reads out as before. It fades in; with Reduce Motion it is there at once.
 */
export function EntryThumb({ thumb, reduceMotion }: { thumb: Thumb; reduceMotion: boolean }) {
  const { theme } = useTheme();
  const opacity = useRef(new Animated.Value(shown.has(thumb) ? 1 : 0)).current;
  return (
    <View style={styles.slot} pointerEvents="none" accessibilityElementsHidden>
      <Animated.View style={[styles.square, { opacity }]}>
        <Image
          // Not expo-image, which would keep the decrypted picture in a disk cache.
          source={{ uri: thumb.dataUrl }}
          resizeMode="cover"
          style={StyleSheet.absoluteFill}
          onLoad={() => {
            if (shown.has(thumb)) return;
            shown.add(thumb);
            if (reduceMotion) {
              opacity.setValue(1);
              return;
            }
            Animated.timing(opacity, {
              toValue: 1,
              duration: FADE_MS,
              useNativeDriver: true,
            }).start();
          }}
        />
        {thumb.isVideo ? (
          <View style={styles.badge}>
            <SymbolView name="play.fill" tintColor={theme.colors.fg} size={9} />
          </View>
        ) : null}
      </Animated.View>
    </View>
  );
}

const styles = StyleSheet.create((theme) => ({
  // Closer to the row's edges than its text: at its full size beside one line of preview too.
  slot: {
    position: 'absolute',
    top: theme.space(2),
    bottom: theme.space(2),
    right: 0,
    justifyContent: 'center',
  },
  square: {
    height: '100%',
    maxHeight: theme.layout.thumb,
    aspectRatio: 1,
    alignItems: 'center',
    justifyContent: 'center',
    overflow: 'hidden',
    borderRadius: theme.shape.tile,
    backgroundColor: theme.colors.surfaceControl,
  },
  badge: {
    width: theme.space(5),
    height: theme.space(5),
    alignItems: 'center',
    justifyContent: 'center',
    borderRadius: theme.space(2.5),
    backgroundColor: theme.colors.card,
  },
}));
