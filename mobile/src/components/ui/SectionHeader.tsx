import type { SFSymbol } from 'expo-symbols';
import type { ReactNode } from 'react';
import { View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { Disc } from './Disc';
import { Title } from './Title';

/** The title above a `Card`, after a disc with its `symbol`. `right` sits after it (a spinner). */
export function SectionHeader(props: { title: string; symbol?: SFSymbol; right?: ReactNode }) {
  return (
    <View style={styles.header}>
      {props.symbol ? <Disc symbol={props.symbol} /> : null}
      <Title type="section" style={styles.title}>
        {props.title}
      </Title>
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
  },
}));
