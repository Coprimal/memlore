import type { SFSymbol } from 'expo-symbols';
import type { ReactNode } from 'react';
import { Image, type ImageSourcePropType, Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { DiscHue } from '@/src/theme/discHues';

import { Disc } from './Disc';

/** What a list shows when it has nothing: a picture or a symbol in a disc, a title, a hint, an action. */
export function EmptyState(props: {
  title: string;
  hint?: string;
  image?: ImageSourcePropType;
  symbol?: SFSymbol;
  /** Of the disc, when it is not the hue of the symbol's meaning. */
  hue?: DiscHue;
  action?: ReactNode;
  testID?: string;
}) {
  return (
    <View testID={props.testID} style={styles.root}>
      {props.image ? (
        // Decorative: the title says what the picture shows.
        <Image source={props.image} accessible={false} resizeMode="contain" style={styles.image} />
      ) : props.symbol ? (
        <Disc symbol={props.symbol} hue={props.hue} large />
      ) : null}
      <View style={styles.text}>
        <Text style={styles.title}>{props.title}</Text>
        {props.hint ? <Text style={styles.hint}>{props.hint}</Text> : null}
      </View>
      {props.action}
    </View>
  );
}

const styles = StyleSheet.create((theme) => ({
  root: {
    alignItems: 'center',
    gap: theme.space(4),
    paddingVertical: theme.space(10),
    paddingHorizontal: theme.space(8),
  },
  image: {
    width: theme.space(28),
    height: theme.space(28),
  },
  text: {
    alignItems: 'center',
    gap: theme.space(1),
  },
  title: {
    ...theme.type.section,
    textAlign: 'center',
    color: theme.colors.fg,
  },
  hint: {
    ...theme.type.label,
    textAlign: 'center',
    color: theme.colors.fgMuted,
  },
}));
