import { useState } from 'react';
import { Text, useWindowDimensions, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { ActionButton } from '@/src/components/ActionButton';
import { PHRASE_WORD_COUNT } from '@/src/components/RecoveryPhraseInput';
import { RecoverySheetSheet } from '@/src/components/RecoverySheetSheet';
import { Card } from '@/src/components/ui/Card';
import { useLargeText } from '@/src/hooks/useLargeText';
import { useScreenPrivacy } from '@/src/hooks/useScreenPrivacy';
import { useTheme } from '@/src/hooks/useTheme';
import { t } from '@/src/i18n';
import { wordsToShow } from '@/src/lib/phraseWords';

/** As wide as a usual word, so the mask has about as many lines as the words. The same for each: it tells no length. */
const MASK = '•'.repeat(9);

/**
 * The 24 words of a recovery phrase, to write down; VoiceOver reads each with
 * its number. Covered while the app is inactive or the screen is recorded,
 * mirrored or AirPlayed (decision 6): the words are then not rendered at all.
 * Never selectable, so it cannot be copied. The button under it makes a page of
 * them; that does not count as having saved them. `resetting`: they are not the
 * vault's words yet.
 */
export function PhraseCard(props: { phrase: string; testID?: string; resetting?: boolean }) {
  const { visible } = useScreenPrivacy();
  const { theme } = useTheme();
  const { fontScale } = useWindowDimensions();
  const large = useLargeText();
  const [sheetOpen, setSheetOpen] = useState(false);
  // What the words took: the mask keeps it, so nothing jumps.
  const [height, setHeight] = useState<number>();
  const words = wordsToShow(props.phrase, visible);
  return (
    <>
      <Card>
        <View testID={props.testID} style={styles.card}>
          {/* Only for VoiceOver: the card has no title of its own on screen. */}
          <View
            accessible
            accessibilityRole="header"
            accessibilityLabel={t('recovery.words_aria')}
            // Covered: VoiceOver says why it finds no word.
            accessibilityValue={words ? undefined : { text: t('mobile.phrase.hidden_spoken') }}
            style={styles.heading}
          />
          {/* Keyed: no view of a word is left behind for the mask to reuse. */}
          {words ? (
            <View
              key="words"
              style={[styles.words, { columnGap: theme.space(1) * fontScale }]}
              onLayout={(event) => setHeight(event.nativeEvent.layout.height)}
            >
              {words.map((word, i) => (
                <Text
                  key={i}
                  accessibilityLabel={t('mobile.phrase.word_spoken', { n: i + 1, word })}
                  style={styles.word}
                  // A word wider than the card shrinks and is not split.
                  numberOfLines={large ? 1 : undefined}
                  adjustsFontSizeToFit={large}
                >
                  {word}
                </Text>
              ))}
            </View>
          ) : (
            <View
              key="mask"
              accessibilityElementsHidden
              style={[styles.words, styles.mask, { columnGap: theme.space(1) * fontScale, height }]}
            >
              {Array.from({ length: PHRASE_WORD_COUNT }, (_, i) => (
                <Text key={i} style={styles.word} numberOfLines={1}>
                  {MASK}
                </Text>
              ))}
            </View>
          )}
        </View>
      </Card>
      <ActionButton
        testID="save-recovery-sheet"
        variant="secondary"
        onPage
        label={t('mobile.transfer.sheet_save')}
        disabled={props.phrase === ''}
        onPress={() => setSheetOpen(true)}
      />
      <RecoverySheetSheet
        visible={sheetOpen}
        onClose={() => setSheetOpen(false)}
        phrase={props.phrase}
        resetting={props.resetting}
      />
    </>
  );
}

const styles = StyleSheet.create((theme) => ({
  card: {
    paddingTop: theme.space(4) + theme.textDrop.md * 2,
    paddingBottom: theme.space(4),
    paddingHorizontal: theme.layout.card,
  },
  // In the padding over the words: an element needs a size for VoiceOver to find it.
  heading: {
    position: 'absolute',
    top: 0,
    left: 0,
    right: 0,
    height: theme.space(4),
  },
  words: {
    flexDirection: 'row',
    flexWrap: 'wrap',
  },
  // It can have a line more than the words.
  mask: {
    overflow: 'hidden',
  },
  word: {
    maxWidth: '100%',
    ...theme.type.body,
    lineHeight: theme.space(8),
    color: theme.colors.fg,
  },
}));
