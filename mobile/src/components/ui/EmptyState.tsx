import type { SFSymbol } from 'expo-symbols';
import type { ReactNode } from 'react';
import { Image, type ImageSourcePropType, Text, View } from 'react-native';
import Animated from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import { useTheme } from '@/src/hooks/useTheme';
import { FADE_IN } from '@/src/theme/motion';

import { Disc } from './Disc';
import { Title } from './Title';

/** What a list shows when it has nothing: a picture or a symbol in a disc, a title, a hint, an action. It fades in. */
export function EmptyState(props: {
  title: string;
  hint?: string;
  image?: ImageSourcePropType;
  symbol?: SFSymbol;
  action?: ReactNode;
  testID?: string;
}) {
  const { theme } = useTheme();
  return (
    // A new one for another skin: what is under an animated view is not repainted.
    <Animated.View key={theme.name} entering={FADE_IN}>
      <View testID={props.testID} style={styles.root}>
        {props.image ? (
          // Decorative: the title says what the picture shows.
          <Image
            source={props.image}
            accessible={false}
            resizeMode="contain"
            style={styles.image}
          />
        ) : props.symbol ? (
          <Disc symbol={props.symbol} large />
        ) : null}
        <View style={styles.text}>
          <Title type="section" header={false} style={styles.title}>
            {props.title}
          </Title>
          {props.hint ? <Text style={styles.hint}>{props.hint}</Text> : null}
        </View>
        {props.action}
      </View>
    </Animated.View>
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
    textAlign: 'center',
  },
  hint: {
    ...theme.type.label,
    textAlign: 'center',
    color: theme.colors.fgMuted,
  },
}));
