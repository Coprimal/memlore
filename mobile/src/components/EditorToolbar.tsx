import { type SFSymbol, SymbolView } from 'expo-symbols';
import { useState } from 'react';
import { ActionSheetIOS, ActivityIndicator, Alert, Pressable, Text, View } from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

import type { EntryEditorHandle, Format, FormatState } from '@/editor/EntryEditorDom';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useReduceMotion } from '@/src/hooks/useReduceMotion';
import { t, type TKey } from '@/src/i18n';

/** The formats a button toggles; its command has the same name. */
type ToggleFormat = Exclude<Format, 'link'>;

type FormatButton = { format: ToggleFormat; symbol: SFSymbol; label: TKey };

/** The first row, before attach. */
const PRIMARY: FormatButton[] = [
  { format: 'bold', symbol: 'bold', label: 'editor:bubble.bold' },
  { format: 'italic', symbol: 'italic', label: 'editor:bubble.italic' },
  { format: 'heading', symbol: 'textformat.size', label: 'editor:bubble.heading' },
  { format: 'bulletList', symbol: 'list.bullet', label: 'editor:slash.bullet_list' },
];

/** The row behind `toolbar-more`, before link. */
const MORE: FormatButton[] = [
  { format: 'strike', symbol: 'strikethrough', label: 'editor:bubble.strike' },
  { format: 'highlight', symbol: 'highlighter', label: 'editor:bubble.highlight' },
  { format: 'orderedList', symbol: 'list.number', label: 'editor:more.ordered_list' },
  { format: 'taskList', symbol: 'checklist', label: 'editor:slash.checklist' },
  { format: 'blockquote', symbol: 'text.quote', label: 'editor:slash.quote' },
];

/** Half the smallest gap: in the full row no tap falls between two buttons. */
const BUTTON_SLOP = { left: 1, right: 1 };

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
 * leaves the WebView focused (and its keyboard up) and only sends `exec`.
 * `toolbar-more` swaps the commands beside it for the remaining ones, so
 * nothing scrolls sideways; it is last in both rows and stays under the finger.
 */
export function EditorToolbar(props: Props) {
  const { state, exec } = props;
  const [more, setMore] = useState(false);
  const reduceMotion = useReduceMotion();

  /** An empty value removes the link. Either way the first row comes back. */
  const setLink = (href: string) => {
    exec('setLink', href);
    setMore(false);
  };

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
                onPress: () => setLink(''),
              },
            ]
          : []),
        { text: t('mobile.link.save'), onPress: (value?: string) => setLink(value ?? '') },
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

  const formats = more ? MORE : PRIMARY;
  return (
    <View style={[styles.bar, !state.focused && styles.atBottom]}>
      <View style={styles.buttons}>
        {formats.map((button) => (
          <ToolbarButton
            key={button.format}
            testID={`toolbar-${button.format}`}
            symbol={button.symbol}
            label={t(button.label)}
            selected={state.active[button.format]}
            reduceMotion={reduceMotion}
            onPress={() => exec(button.format)}
          />
        ))}
        {more ? (
          <ToolbarButton
            testID="toolbar-link"
            symbol="link"
            label={t('editor:bubble.link')}
            selected={state.active.link}
            reduceMotion={reduceMotion}
            onPress={editLink}
          />
        ) : (
          <AttachButton adding={props.adding} reduceMotion={reduceMotion} onPress={attach} />
        )}
        <ToolbarButton
          testID="toolbar-more"
          symbol="ellipsis"
          label={t('mobile.toolbar.more')}
          selected={more}
          reduceMotion={reduceMotion}
          onPress={() => setMore(!more)}
        />
      </View>
      <Pressable
        testID="toolbar-done"
        accessibilityRole="button"
        onPress={() => exec('blur')}
        style={({ pressed }) => [
          styles.done,
          pressed && styles.buttonPressed,
          pressed && !reduceMotion && styles.scaled,
        ]}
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
  reduceMotion: boolean;
  onPress: () => void;
}) {
  const { theme } = useUnistyles();
  return (
    <Pressable
      testID={props.testID}
      accessibilityRole="button"
      accessibilityLabel={props.label}
      accessibilityState={{ selected: props.selected }}
      hitSlop={BUTTON_SLOP}
      onPress={props.onPress}
      style={({ pressed }) => [
        styles.button,
        props.selected && styles.buttonSelected,
        pressed && styles.buttonPressed,
        pressed && !props.reduceMotion && styles.scaled,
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

/** Dims at once while an attach runs; the spinner comes after a moment, in the same slot. */
function AttachButton(props: { adding: boolean; reduceMotion: boolean; onPress: () => void }) {
  const { theme } = useUnistyles();
  const { adding } = props;
  const spinner = useDelayed(adding);
  return (
    <Pressable
      testID="toolbar-attach"
      accessibilityRole="button"
      accessibilityLabel={adding ? t('mobile.media.adding') : t('mobile.media.attach')}
      accessibilityState={{ disabled: adding, busy: adding }}
      disabled={adding}
      hitSlop={BUTTON_SLOP}
      onPress={props.onPress}
      style={({ pressed }) => [
        styles.button,
        pressed && styles.buttonPressed,
        pressed && !props.reduceMotion && styles.scaled,
        adding && !spinner && styles.buttonBusy,
      ]}
    >
      {spinner ? (
        <ActivityIndicator color={theme.colors.fgSecondary} />
      ) : (
        <SymbolView name="photo.badge.plus" tintColor={theme.colors.fg} size={20} />
      )}
    </Pressable>
  );
}

const styles = StyleSheet.create((theme, rt) => ({
  bar: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(0.5),
    paddingVertical: theme.space(0.5),
    paddingHorizontal: theme.space(1),
    borderTopWidth: StyleSheet.hairlineWidth,
    borderTopColor: theme.colors.borderSubtle,
    backgroundColor: theme.colors.panel2,
  },
  // No keyboard under it: keep it above the home indicator.
  atBottom: {
    paddingBottom: rt.insets.bottom,
  },
  // Seven buttons and "Done" fit 390 pt; the buttons shrink evenly on a
  // narrower phone or beside a larger "Done".
  buttons: {
    flex: 1,
    flexDirection: 'row',
    justifyContent: 'space-between',
    gap: theme.space(0.5),
  },
  button: {
    width: theme.space(11),
    height: theme.space(11),
    flexShrink: 1,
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
  scaled: {
    transform: [{ scale: 0.97 }],
  },
  done: {
    minHeight: theme.space(11),
    justifyContent: 'center',
    // Baloo 2 sits about 2 pt high in its line, so this centres the label.
    paddingTop: theme.space(1),
    paddingHorizontal: theme.space(2),
    borderRadius: theme.radii.sm,
  },
  doneLabel: {
    ...theme.type.bodyStrong,
    color: theme.colors.accentText,
  },
}));
