import type { ReactNode } from 'react';
import { type StyleProp, View, type ViewStyle } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

/**
 * The panel around a group of rows. `style` is for layout (margins, padding). `slice`: only a
 * part of a panel shows (`CardSlice`).
 */
export function Card(props: {
  children: ReactNode;
  slice?: boolean;
  style?: StyleProp<ViewStyle>;
}) {
  return (
    <View style={[styles.card, props.slice && styles.slice, props.style]}>{props.children}</View>
  );
}

const styles = StyleSheet.create((theme) => ({
  card: {
    overflow: 'hidden',
    ...theme.material.panel,
    borderRadius: theme.shape.panel,
  },
  slice: theme.material.slice,
}));
