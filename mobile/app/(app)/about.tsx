import Constants from 'expo-constants';
import { Image, ScrollView, Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { Card } from '@/src/components/ui/Card';
import { ListRow } from '@/src/components/ui/ListRow';
import { SectionHeader } from '@/src/components/ui/SectionHeader';
import { t } from '@/src/i18n';
import { FONTS, oflBlocks } from '@/src/lib/fontLicences';

const LICENCE = oflBlocks();

/** The app's version, and the fonts it is built with under the licence they ask to be shown. */
export default function AboutScreen() {
  return (
    <ScrollView testID="about-screen" contentContainerStyle={styles.content}>
      <View style={styles.brand}>
        {/* Decorative: the wordmark says the name. */}
        <Image
          source={require('@/assets/images/mascot.png')}
          accessible={false}
          resizeMode="contain"
          style={styles.mascot}
        />
        {/* The product name, never translated. */}
        <Text accessibilityRole="header" style={styles.wordmark}>
          Memlore
        </Text>
        <Text testID="about-version" style={styles.version}>
          {t('settings:about_section.version', { version: Constants.expoConfig?.version ?? '' })}
        </Text>
      </View>
      <SectionHeader title={t('mobile.about.fonts')} symbol="textformat" />
      <Card>
        {FONTS.map(({ family, copyright }) => (
          <ListRow key={family} label={family} hint={copyright} />
        ))}
      </Card>
      {/* In English in every language, as the licence is. */}
      <Card style={styles.licence}>
        {LICENCE.map(({ text, heading }, index) => (
          <Text
            key={index}
            accessibilityLanguage="en"
            accessibilityRole={heading ? 'header' : undefined}
            style={heading ? styles.heading : styles.paragraph}
          >
            {text}
          </Text>
        ))}
      </Card>
    </ScrollView>
  );
}

const styles = StyleSheet.create((theme, rt) => ({
  content: {
    paddingBottom: rt.insets.bottom + theme.space(7),
    paddingHorizontal: theme.layout.gutter,
  },
  brand: {
    alignItems: 'center',
    gap: theme.space(1),
    paddingTop: theme.space(2),
  },
  mascot: {
    width: theme.space(28),
    height: theme.space(28),
  },
  wordmark: {
    ...theme.type.wordmark,
    color: theme.colors.fg,
  },
  version: {
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
  licence: {
    gap: theme.space(3),
    marginTop: theme.layout.gap,
    padding: theme.layout.card,
  },
  heading: {
    ...theme.type.bodyStrong,
    color: theme.colors.fg,
  },
  paragraph: {
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
}));
