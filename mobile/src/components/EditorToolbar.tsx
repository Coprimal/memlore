import { type SFSymbol, SymbolView } from 'expo-symbols';
import { useEffect, useState } from 'react';
import {
  ActionSheetIOS,
  ActivityIndicator,
  Alert,
  Pressable,
  ScrollView,
  Text,
  View,
} from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

import type { EntryEditorHandle, Format, FormatState } from '@/editor/EntryEditorDom';
import { t, type TKey } from '@/src/i18n';

/** The formats a button toggles; its command has the same name. */
type ToggleFormat = Exclude<Format, 'link'>;

const BUTTONS: { format: ToggleFormat; symbol: SFSymbol; label: TKey }[] = [
  { format: 'bold', symbol: 'bold', label: 'editor:bubble.bold' },
  { format: 'italic', symbol: 'italic', label: 'editor:bubble.italic' },
  { format: 'strike', symbol: 'strikethrough', label: 'editor:bubble.strike' },
  { format: 'highlight', symbol: 'highlighter', label: 'editor:bubble.highlight' },
  { format: 'heading', symbol: 'textformat.size', label: 'editor:bubble.heading' },
  { format: 'bulletList', symbol: 'list.bullet', label: 'editor:slash.bullet_list' },
  { format: 'orderedList', symbol: 'list.number', label: 'editor:more.ordered_list' },
  { format: 'taskList', symbol: 'checklist', label: 'editor:slash.checklist' },
  { format: 'blockquote', symbol: 'text.quote', label: 'editor:slash.quote' },
];

/** How long an attach runs before its spinner shows. */
const SPINNER_DELAY_MS = 150;

type Props = {
  state: FormatState;
  exec: EntryEditorHandle['exec'];
  /** An attach runs: the attach button waits. */
  adding: boolean;
  cameraAvailable: boolean;
  /** Called once the action sheet has gone, so a picker can be presented. */
  onPickMedia: () => void;
  onCaptureMedia: () => void;
};

/**
 * The formatting bar above the keyboard while the editor is focused, and at the
 * bottom of the screen while an attach runs without the keyboard. Its
 * buttons are `Pressable`s, which never become first responder, so a press
 * leaves the WebView focused (and its keyboard up) and only sends `exec`. The
 * attach button stays outside the scrolling row, so it always shows.
 */
export function EditorToolbar(props: Props) {
  const { state, exec } = props;

  const editLink = () => {
    const href = state.linkHref;
    Alert.prompt(
      t('mobile.link.edit_title'),
      t('mobile.link.edit_message'),
      [
        { text: t('common:confirm_dialog.cancel'), style: 'cancel' },
        ...(href !== null
          ? [
              {
                text: t('mobile.link.remove'),
                style: 'destructive' as const,
                onPress: () => exec('setLink', ''),
              },
            ]
          : []),
        // An empty value removes the link.
        { text: t('mobile.link.save'), onPress: (value?: string) => exec('setLink', value ?? '') },
      ],
      'plain-text',
      href ?? '',
      'url',
    );
  };

  /** The sheet can outlive this bar (it may take the editor's focus). */
  const attach = () => {
    const { cameraAvailable, onPickMedia, onCaptureMedia } = props;
    const options = [t('mobile.media.photo_library')];
    if (cameraAvailable) options.push(t('mobile.media.camera'));
    options.push(t('common:confirm_dialog.cancel'));
    ActionSheetIOS.showActionSheetWithOptions(
      { options, cancelButtonIndex: options.length - 1 },
      (index) => {
        // iOS calls back once the sheet is dismissed; one frame more to be sure.
        if (index === 0) requestAnimationFrame(onPickMedia);
        else if (index === 1 && cameraAvailable) requestAnimationFrame(onCaptureMedia);
      },
    );
  };

  return (
    <View style={[styles.bar, !state.focused && styles.atBottom]}>
      {/* TODO(later): the buttons overflow narrow phones (docs/LATER.md "Mobile M3a notes"). */}
      <ScrollView
        horizontal
        keyboardShouldPersistTaps="always"
        showsHorizontalScrollIndicator={false}
        contentContainerStyle={styles.buttons}
      >
        {BUTTONS.map((button) => (
          <ToolbarButton
            key={button.format}
            testID={`toolbar-${button.format}`}
            symbol={button.symbol}
            label={t(button.label)}
            selected={state.active[button.format]}
            onPress={() => exec(button.format)}
          />
        ))}
        <ToolbarButton
          testID="toolbar-link"
          symbol="link"
          label={t('editor:bubble.link')}
          selected={state.active.link}
          onPress={editLink}
        />
      </ScrollView>
      <AttachButton adding={props.adding} onPress={attach} />
      <Pressable
        testID="toolbar-done"
        accessibilityRole="button"
        onPress={() => exec('blur')}
        style={styles.done}
      >
        <Text style={styles.doneLabel}>{t('mobile.done')}</Text>
      </Pressable>
    </View>
  );
}

function ToolbarButton(props: {
  testID: string;
  symbol: SFSymbol;
  label: string;
  selected: boolean;
  onPress: () => void;
}) {
  const { theme } = useUnistyles();
  return (
    <Pressable
      testID={props.testID}
      accessibilityRole="button"
      accessibilityLabel={props.label}
      accessibilityState={{ selected: props.selected }}
      onPress={props.onPress}
      style={({ pressed }) => [
        styles.button,
        props.selected && styles.buttonSelected,
        pressed && styles.buttonPressed,
      ]}
    >
      <SymbolView
        name={props.symbol}
        tintColor={props.selected ? theme.colors.accentText : theme.colors.fg}
        size={20}
      />
    </Pressable>
  );
}

/** Dims at once while an attach runs; the spinner and its text come after a moment. */
function AttachButton(props: { adding: boolean; onPress: () => void }) {
  const { theme } = useUnistyles();
  const { adding } = props;
  const spinner = useDelayed(adding, SPINNER_DELAY_MS);
  return (
    <Pressable
      testID="toolbar-attach"
      accessibilityRole="button"
      accessibilityLabel={adding ? t('mobile.media.adding') : t('mobile.media.attach')}
      accessibilityState={{ disabled: adding, busy: adding }}
      disabled={adding}
      onPress={props.onPress}
      style={({ pressed }) => [
        styles.button,
        pressed && styles.buttonPressed,
        adding && !spinner && styles.buttonBusy,
        spinner && styles.buttonAdding,
      ]}
    >
      {spinner ? (
        <>
          <ActivityIndicator color={theme.colors.fgSecondary} />
          <Text style={styles.addingLabel}>{t('mobile.media.adding')}</Text>
        </>
      ) : (
        <SymbolView name="photo.badge.plus" tintColor={theme.colors.fg} size={20} />
      )}
    </Pressable>
  );
}

/** `on`, but only once it has stayed true for `ms`. */
function useDelayed(on: boolean, ms: number): boolean {
  const [shown, setShown] = useState(false);
  useEffect(() => {
    if (!on) {
      setShown(false);
      return;
    }
    const timer = setTimeout(() => setShown(true), ms);
    return () => clearTimeout(timer);
  }, [on, ms]);
  return on && shown;
}

const styles = StyleSheet.create((theme, rt) => ({
  bar: {
    flexDirection: 'row',
    alignItems: 'center',
    borderTopWidth: StyleSheet.hairlineWidth,
    borderTopColor: theme.colors.borderSubtle,
    backgroundColor: theme.colors.panel2,
  },
  // No keyboard under it: keep it above the home indicator.
  atBottom: {
    paddingBottom: rt.insets.bottom,
  },
  buttons: {
    alignItems: 'center',
    paddingHorizontal: theme.space(1),
    gap: theme.space(0.5),
  },
  button: {
    width: 44,
    height: 44,
    alignItems: 'center',
    justifyContent: 'center',
    borderRadius: theme.radii.sm,
  },
  buttonSelected: {
    backgroundColor: theme.colors.accentSoft,
  },
  buttonPressed: {
    backgroundColor: theme.colors.surfaceControlHover,
  },
  buttonBusy: {
    opacity: 0.6,
  },
  buttonAdding: {
    width: 'auto',
    flexDirection: 'row',
    gap: theme.space(2),
    paddingHorizontal: theme.space(2),
  },
  addingLabel: {
    fontSize: 14,
    color: theme.colors.fgSecondary,
  },
  done: {
    height: 44,
    justifyContent: 'center',
    paddingHorizontal: theme.space(4),
  },
  doneLabel: {
    fontSize: 17,
    fontWeight: '600',
    color: theme.colors.accentText,
  },
}));
