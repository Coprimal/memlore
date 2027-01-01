import { Image, Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { Title } from './Title';

/** The top of the screens shown before the vault opens: the mascot, the wordmark, what to do here. */
export function BrandHeader(props: { title: string; subtitle: string; subtitleTestID?: string }) {
  return (
    <View style={styles.root}>
      {/* Decorative: the wordmark says the name. */}
      <Image
        source={require('@/assets/images/mascot.png')}
        accessible={false}
        resizeMode="contain"
        style={styles.mascot}
      />
      {/* The product name, never translated. */}
      <Title type="wordmark" header={false}>
        Memlore
      </Title>
      <View style={styles.text}>
        <Title type="section" style={styles.title}>
          {props.title}
        </Title>
        <Text testID={props.subtitleTestID} style={styles.subtitle}>
          {props.subtitle}
        </Text>
      </View>
    </View>
  );
}

const styles = StyleSheet.create((theme) => ({
  root: {
    alignItems: 'center',
    gap: theme.space(1),
    marginBottom: theme.space(1),
  },
  mascot: {
    width: theme.space(28),
    height: theme.space(28),
  },
  text: {
    alignItems: 'center',
    gap: theme.space(0.5),
  },
  title: {
    textAlign: 'center',
  },
  subtitle: {
    ...theme.type.label,
    textAlign: 'center',
    color: theme.colors.fgSecondary,
  },
}));
