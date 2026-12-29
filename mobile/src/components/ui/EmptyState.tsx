import { type SFSymbol, SymbolView } from 'expo-symbols';
import type { ReactNode } from 'react';
import { Image, type ImageSourcePropType, Text, View } from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

/** What a list shows when it has nothing: a picture or a symbol, a title, a hint, an action. */
export function EmptyState(props: {
  title: string;
  hint?: string;
  image?: ImageSourcePropType;
  symbol?: SFSymbol;
  action?: ReactNode;
  testID?: string;
}) {
  const { theme } = useUnistyles();
  return (
    <View testID={props.testID} style={styles.root}>
      {props.image ? (
        // Decorative: the title says what the picture shows.
        <Image source={props.image} accessible={false} resizeMode="contain" style={styles.image} />
      ) : props.symbol ? (
        <SymbolView name={props.symbol} tintColor={theme.colors.fgMuted} size={44} />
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
    width: theme.space(24),
    height: theme.space(24),
  },
  text: {
    alignItems: 'center',
    gap: theme.space(1),
  },
  title: {
    ...theme.type.bodyStrong,
    textAlign: 'center',
    color: theme.colors.fg,
  },
  hint: {
    ...theme.type.label,
    textAlign: 'center',
    color: theme.colors.fgMuted,
  },
}));
