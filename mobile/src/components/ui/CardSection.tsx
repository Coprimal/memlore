import type { ReactNode } from 'react';
import { Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { NoticeBox } from './NoticeBox';

/**
 * A block inside a `Card` for what is not one row: a title, the text that
 * explains it, a warning, then its controls.
 */
export function CardSection(props: {
  testID?: string;
  title?: string;
  body?: string;
  warning?: string;
  /** The card's first block: the others stand closer to what is above (their paddings add up). */
  first?: boolean;
  /** Under a `ListRow`, which has less room below its text than a section. */
  afterRow?: boolean;
  children?: ReactNode;
}) {
  return (
    <View
      testID={props.testID}
      style={[styles.section, !props.first && styles.separated, props.afterRow && styles.afterRow]}
    >
      {props.title || props.body ? (
        <View style={styles.text}>
          {props.title ? (
            <Text accessibilityRole="header" style={styles.title}>
              {props.title}
            </Text>
          ) : null}
          {props.body ? <Text style={styles.body}>{props.body}</Text> : null}
        </View>
      ) : null}
      {props.warning ? <NoticeBox tone="warning" text={props.warning} /> : null}
      {props.children}
    </View>
  );
}

const styles = StyleSheet.create((theme) => ({
  section: {
    gap: theme.space(3),
    padding: theme.layout.card,
  },
  separated: {
    marginTop: -theme.space(4),
  },
  afterRow: {
    marginTop: 0,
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
}));
