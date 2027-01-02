import type { SFSymbol } from 'expo-symbols';
import { useEffect, useState } from 'react';
import { View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { ActionButton } from '@/src/components/ActionButton';
import { ColorRow } from '@/src/components/ColorRow';
import { FormError } from '@/src/components/FormScreen';
import { Disc } from '@/src/components/ui/Disc';
import { FormCard } from '@/src/components/ui/FormCard';
import { Sheet } from '@/src/components/ui/Sheet';
import { TextField } from '@/src/components/ui/TextField';
import { useDelayed } from '@/src/hooks/useDelayed';
import { t } from '@/src/i18n';

/**
 * A sheet that asks for one name: a new journal, or another name for a journal
 * or a tag. `onSubmit` stores the trimmed name and resolves null, which closes
 * the sheet, or why it was refused, which shows under the button. For a journal
 * it also has the colours (`colorChoice`), whose choice the caller holds and stores.
 */
export function NameSheet(props: {
  visible: boolean;
  title: string;
  symbol: SFSymbol;
  /** Of the disc: a journal's own colour. */
  color?: string;
  /** The field's text when the sheet opens. */
  initialName: string;
  placeholder: string;
  accessibilityLabel: string;
  /** Shown for an empty name. */
  requiredMessage: string;
  /** The colours under the field: the one that is chosen, or null, and a tap on one. */
  colorChoice?: { selected: string | null; onSelect: (hex: string) => void };
  submitLabel: string;
  onSubmit: (name: string) => Promise<string | null>;
  onClose: () => void;
  /** iOS: the sheet is gone. The caller lets go of the name, as the sheet does. */
  onDismissed?: () => void;
}) {
  const { visible, colorChoice } = props;
  const [name, setName] = useState(props.initialName);
  const [error, setError] = useState<string | null>(null);
  // Of submits: an error that stays the same is spoken again.
  const [attempt, setAttempt] = useState(0);
  const [busy, setBusy] = useState(false);
  const spinner = useDelayed(busy);

  // Each opening starts from the current name. The error goes on the way out too: left until
  // the next opening, it would be spoken there before this effect clears it.
  useEffect(() => {
    if (!visible) {
      setError(null);
      return;
    }
    setName(props.initialName);
    setError(null);
    setBusy(false);
  }, [visible]);

  async function submit() {
    if (busy) return;
    setAttempt((n) => n + 1);
    const trimmed = name.trim();
    if (!trimmed) {
      setError(props.requiredMessage);
      return;
    }
    setError(null);
    setBusy(true);
    const refusal = await props.onSubmit(trimmed);
    setBusy(false);
    if (refusal === null) props.onClose();
    else setError(refusal);
  }

  return (
    <Sheet
      testID="name-sheet"
      visible={visible}
      title={props.title}
      left={{
        testID: 'name-sheet-cancel',
        label: t('common:confirm_dialog.cancel'),
        disabled: busy,
        onPress: props.onClose,
      }}
      spinner={spinner}
      onClose={props.onClose}
      onDismissed={() => {
        if (visible) return;
        setName('');
        props.onDismissed?.();
      }}
      locked
      tall
    >
      <View style={styles.disc}>
        <Disc symbol={props.symbol} color={props.color} large />
      </View>
      <FormCard>
        <TextField
          testID="name-sheet-input"
          value={name}
          onChangeText={(value) => {
            setName(value);
            setError(null);
          }}
          placeholder={props.placeholder}
          accessibilityLabel={props.accessibilityLabel}
          autoFocus
          returnKeyType="done"
          onSubmitEditing={() => void submit()}
        />
        {colorChoice ? (
          <ColorRow
            selected={colorChoice.selected}
            disabled={busy}
            onSelect={(hex) => {
              colorChoice.onSelect(hex);
              setError(null);
            }}
          />
        ) : null}
        <ActionButton
          testID="name-sheet-submit"
          size="lg"
          label={props.submitLabel}
          disabled={busy}
          onPress={() => void submit()}
        />
        <FormError message={error} attempt={attempt} />
      </FormCard>
    </Sheet>
  );
}

const styles = StyleSheet.create((theme) => ({
  disc: {
    alignItems: 'center',
    paddingVertical: theme.space(2),
  },
}));
