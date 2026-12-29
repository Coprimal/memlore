import type { ReactNode } from 'react';
import { Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

/** The title above a `Card`. `right` sits after it (a spinner). */
export function SectionHeader(props: { title: string; right?: ReactNode }) {
  return (
    <View style={styles.header}>
      <Text accessibilityRole="header" style={styles.title}>
        {props.title}
      </Text>
      {props.right}
    </View>
  );
}

const styles = StyleSheet.create((theme) => ({
  header: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(2),
    paddingTop: theme.space(6),
    paddingBottom: theme.space(2),
  },
  title: {
    flexShrink: 1,
    ...theme.type.section,
    color: theme.colors.fgMuted,
  },
}));
