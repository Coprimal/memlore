import type { ReactNode } from 'react';
import { type StyleProp, View, type ViewStyle } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

/** A soft clay panel for a group of rows. `style` is for layout (margins, padding). */
export function Card(props: { children: ReactNode; style?: StyleProp<ViewStyle> }) {
  return <View style={[styles.card, props.style]}>{props.children}</View>;
}

const styles = StyleSheet.create((theme) => ({
  card: {
    overflow: 'hidden',
    ...theme.clay.panel,
    borderRadius: theme.shape.panel,
  },
}));
