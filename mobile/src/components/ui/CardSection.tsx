import type { ReactNode } from 'react';
import { Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

/**
 * A block inside a `Card` for what is not one row: a title, the text that
 * explains it, a warning, then its controls.
 */
export function CardSection(props: {
  testID?: string;
  title?: string;
  body?: string;
  warning?: string;
  /** The card's first block: no separator above it. */
  first?: boolean;
  children?: ReactNode;
}) {
  return (
    <View testID={props.testID} style={[styles.section, !props.first && styles.separated]}>
      {props.title || props.body || props.warning ? (
        <View style={styles.text}>
          {props.title ? <Text style={styles.title}>{props.title}</Text> : null}
          {props.body ? <Text style={styles.body}>{props.body}</Text> : null}
          {props.warning ? <Text style={styles.warning}>{props.warning}</Text> : null}
        </View>
      ) : null}
      {props.children}
    </View>
  );
}

const styles = StyleSheet.create((theme) => ({
  section: {
    gap: theme.space(3),
    padding: theme.space(4),
  },
  separated: {
    borderTopWidth: StyleSheet.hairlineWidth,
    borderTopColor: theme.colors.borderSubtle,
  },
  text: {
    gap: theme.space(1),
  },
  title: {
    ...theme.type.bodyStrong,
    color: theme.colors.fg,
  },
  body: {
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
  warning: {
    ...theme.type.label,
    marginTop: theme.space(1),
    color: theme.colors.warningText,
  },
}));
