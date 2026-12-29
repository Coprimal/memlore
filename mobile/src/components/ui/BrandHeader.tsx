import { Image, Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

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
      <Text style={styles.wordmark}>Memlore</Text>
      <View style={styles.text}>
        <Text accessibilityRole="header" style={styles.title}>
          {props.title}
        </Text>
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
    width: theme.space(24),
    height: theme.space(24),
  },
  wordmark: {
    ...theme.type.wordmark,
    color: theme.colors.fg,
  },
  text: {
    alignItems: 'center',
    gap: theme.space(0.5),
  },
  title: {
    ...theme.type.bodyStrong,
    textAlign: 'center',
    color: theme.colors.fg,
  },
  subtitle: {
    ...theme.type.label,
    textAlign: 'center',
    color: theme.colors.fgSecondary,
  },
}));
