import { useRef, useState } from 'react';
import { Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { ActionButton } from '@/src/components/ActionButton';
import { NoticeBox } from '@/src/components/ui/NoticeBox';
import { TextField } from '@/src/components/ui/TextField';
import { useRecoverySheet } from '@/src/hooks/useRecoverySheet';
import { useScreenPrivacy } from '@/src/hooks/useScreenPrivacy';
import { t } from '@/src/i18n';
import { transferErrorKey } from '@/src/lib/transfer';

/** A recovery phrase is 24 words. */
export const PHRASE_WORD_COUNT = 24;

/** The phrase as the engine reads it: lower case, single spaces, no edges. */
export function normalizePhrase(raw: string): string {
  return raw.trim().toLowerCase().split(/\s+/).filter(Boolean).join(' ');
}

/** How many words the field holds (whatever the spacing). */
export function phraseWordCount(raw: string): number {
  const normalized = normalizePhrase(raw);
  return normalized === '' ? 0 : normalized.split(' ').length;
}

/**
 * The 24-word recovery phrase field (onboarding, re-pair). A secure field:
 * masked, never copied or cut, no autocorrect, suggestions or keyboard
 * learning; pasting still works. It is not rendered while the app is
 * inactive or the screen is recorded, mirrored or AirPlayed (the M1 rule for
 * the phrase); the value stays in the parent's state and is never logged.
 * Only the word count shows under it, and a hint: iOS clears a secure field
 * on the first key typed after it regains focus, so the phrase goes in at once.
 *
 * The button under it fills the field from a recovery sheet (a PDF or a picture).
 * It never submits, and it is off while the field is not rendered. `disabled`
 * turns only that button off. `active`: false while the form is hidden (a sheet
 * that stays mounted); words read then, or while `disabled`, are dropped, so
 * none reach a form that has already cleared its field.
 */
export function RecoveryPhraseInput(props: {
  testID: string;
  value: string;
  onChangeText: (text: string) => void;
  autoFocus?: boolean;
  onSubmitEditing?: () => void;
  disabled?: boolean;
  active?: boolean;
}) {
  const { visible } = useScreenPrivacy();
  const { picking, pick } = useRecoverySheet();
  const [imported, setImported] = useState(false);
  const [importError, setImportError] = useState<string | null>(null);
  // The handler of the last render: the picker can be up for minutes.
  const onChangeText = useRef(props.onChangeText);
  onChangeText.current = props.onChangeText;
  // Read after the picker: decoding a sheet takes a while, and the form can
  // close or start its call meanwhile.
  const takes = useRef(true);
  takes.current = (props.active ?? true) && !props.disabled;
  const label = t('onboard.passphrase_label');
  const wordCount = phraseWordCount(props.value);

  function type(text: string) {
    setImported(false);
    setImportError(null);
    props.onChangeText(text);
  }

  async function importSheet() {
    setImported(false);
    setImportError(null);
    const picked = await pick();
    if (!takes.current) return;
    if ('phrase' in picked) {
      onChangeText.current(picked.phrase);
      setImported(true);
    } else if (picked.error !== null) {
      setImportError(t(transferErrorKey('read_sheet', picked.error)));
    }
  }

  return (
    <View style={styles.field}>
      <Text style={styles.label}>{label}</Text>
      {visible ? (
        <TextField
          testID={props.testID}
          accessibilityLabel={label}
          value={props.value}
          onChangeText={type}
          autoFocus={props.autoFocus}
          onSubmitEditing={props.onSubmitEditing}
          placeholder={t('mobile.phrase_placeholder')}
          // Secure: masked, and iOS offers no copy or cut. Single line (iOS
          // ignores secure entry on a multiline field).
          secureTextEntry
          // With a line height iOS draws the 24 words on two lines once the
          // field has lost the focus, the second one outside the box ("clip"
          // gives one line that runs out of the box on the right).
          lineBreakModeIOS="tail"
          autoCapitalize="none"
          autoCorrect={false}
          spellCheck={false}
          // No iCloud Keychain prompts: the phrase never goes to the OS.
          autoComplete="off"
          textContentType="none"
        />
      ) : (
        // The same box, empty: nothing of the phrase while it may be seen.
        <View style={styles.hidden} />
      )}
      <View>
        <Text style={styles.count}>
          {t('onboard.passphrase_word_count', { count: wordCount })}
        </Text>
        <Text style={styles.count}>{t('mobile.phrase_hint')}</Text>
        {/* Not once the form has cleared the field. */}
        {imported && wordCount === PHRASE_WORD_COUNT ? (
          <Text testID="recovery-sheet-imported" style={styles.count}>
            {t('mobile.transfer.sheet_imported')}
          </Text>
        ) : null}
      </View>
      <ActionButton
        testID="import-recovery-sheet"
        variant="ghost"
        size="sm"
        label={t('mobile.transfer.sheet_import')}
        disabled={props.disabled || picking || !visible}
        onPress={() => void importSheet()}
      />
      {importError ? (
        <NoticeBox
          testID="import-recovery-sheet-error"
          tone="danger"
          text={importError}
          announce
        />
      ) : null}
    </View>
  );
}

const styles = StyleSheet.create((theme) => ({
  field: {
    gap: theme.space(1.5),
  },
  label: {
    ...theme.type.label,
    color: theme.colors.fg,
  },
  // As `TextField`, so nothing jumps when one replaces the other.
  hidden: {
    ...theme.material.well.rest,
    minHeight: theme.control.field,
    borderRadius: theme.shape.area,
  },
  count: {
    ...theme.type.caption,
    color: theme.colors.fgSecondary,
  },
}));
