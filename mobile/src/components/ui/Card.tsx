import type { ReactNode } from 'react';
import { type StyleProp, View, type ViewStyle } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

/** The panel around a group of rows. `style` is for layout (margins, padding). */
export function Card(props: { children: ReactNode; style?: StyleProp<ViewStyle> }) {
  return <View style={[styles.card, props.style]}>{props.children}</View>;
}

const styles = StyleSheet.create((theme) => ({
  card: {
    overflow: 'hidden',
    ...theme.material.panel,
    borderRadius: theme.shape.panel,
  },
}));
