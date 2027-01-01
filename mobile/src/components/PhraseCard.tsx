import { useState } from 'react';
import { Text } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { ActionButton } from '@/src/components/ActionButton';
import { RecoverySheetSheet } from '@/src/components/RecoverySheetSheet';
import { Card } from '@/src/components/ui/Card';
import { useScreenPrivacy } from '@/src/hooks/useScreenPrivacy';
import { t } from '@/src/i18n';

/** One dot per letter keeps the box the same size, so nothing jumps. */
export function coverPhrase(phrase: string): string {
  return phrase.replace(/\S/g, '•');
}

/**
 * The 24 words of a recovery phrase, to write down. Covered while the app is
 * inactive or the screen is recorded, mirrored or AirPlayed (decision 6).
 * Never selectable, so it cannot be copied. The button under it makes a page of
 * them; that does not count as having saved them. `resetting`: they are not the
 * vault's words yet.
 */
export function PhraseCard(props: { phrase: string; testID?: string; resetting?: boolean }) {
  const { visible } = useScreenPrivacy();
  const [sheetOpen, setSheetOpen] = useState(false);
  return (
    <>
      <Card style={styles.card}>
        <Text
          testID={props.testID}
          accessibilityLabel={t('recovery.words_aria')}
          style={styles.phrase}
        >
          {visible ? props.phrase : coverPhrase(props.phrase)}
        </Text>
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
  phrase: {
    ...theme.type.body,
    lineHeight: theme.space(8),
    color: theme.colors.fg,
  },
}));
