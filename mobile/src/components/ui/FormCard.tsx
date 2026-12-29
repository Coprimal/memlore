import type { ReactNode } from 'react';
import { StyleSheet } from 'react-native-unistyles';

import { Card } from './Card';

/** The panel of a form (a screen's or a sheet's): its fields, its button, then its error. */
export function FormCard(props: { children: ReactNode }) {
  return <Card style={styles.form}>{props.children}</Card>;
}

const styles = StyleSheet.create((theme) => ({
  form: {
    gap: theme.space(4),
    padding: theme.layout.card,
  },
}));
