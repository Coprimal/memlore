import type { ReactNode } from 'react';
import { View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { useFormReveal } from '@/src/components/FormScreen';

import { Card } from './Card';

/**
 * The panel of a form (a screen's or a sheet's): its fields, its button, then its error. In a
 * sheet, typing in it keeps the button above the keyboard.
 */
export function FormCard(props: { children: ReactNode }) {
  const reveal = useFormReveal();
  return (
    <View {...reveal}>
      <Card style={styles.form}>{props.children}</Card>
    </View>
  );
}

const styles = StyleSheet.create((theme) => ({
  form: {
    gap: theme.space(4),
    padding: theme.layout.card,
  },
}));
