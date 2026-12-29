import type { ReactNode } from 'react';
import { type StyleProp, View, type ViewStyle } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { raised } from './raised';

/** A raised surface for a group of rows. `style` is for layout (margins, padding). */
export function Card(props: { children: ReactNode; style?: StyleProp<ViewStyle> }) {
  return <View style={[styles.card, props.style]}>{props.children}</View>;
}

const styles = StyleSheet.create((theme) => ({
  card: {
    overflow: 'hidden',
    borderWidth: StyleSheet.hairlineWidth,
    borderColor: theme.colors.borderCard,
    borderRadius: theme.radii.lg,
    backgroundColor: theme.colors.elevated,
    boxShadow: raised(theme.elevation[1]),
  },
}));
