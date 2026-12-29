import type { SFSymbol } from 'expo-symbols';
import type { ReactNode } from 'react';
import { Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { DiscHue } from '@/src/theme/discHues';

import { Disc } from './Disc';

/** The title above a `Card`, after a disc with its `symbol`. `right` sits after it (a spinner). */
export function SectionHeader(props: {
  title: string;
  symbol?: SFSymbol;
  /** Of the disc, when it is not the hue of the symbol's meaning. */
  hue?: DiscHue;
  right?: ReactNode;
}) {
  return (
    <View style={styles.header}>
      {props.symbol ? <Disc symbol={props.symbol} hue={props.hue} /> : null}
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
    gap: theme.space(3),
    paddingTop: theme.space(7),
    paddingBottom: theme.space(3),
  },
  title: {
    flexShrink: 1,
    ...theme.type.section,
    color: theme.colors.fg,
  },
}));
