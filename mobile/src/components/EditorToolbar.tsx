import { type SFSymbol, SymbolView } from 'expo-symbols';
import { useState } from 'react';
import { Alert, Text, View } from 'react-native';
import Animated from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import type { EntryEditorHandle, Format, FormatState } from '@/editor/EntryEditorDom';
import { Slab } from '@/src/components/ui/Slab';
import { Spinner } from '@/src/components/ui/Spinner';
import { useDelayed } from '@/src/hooks/useDelayed';
import { CONTROL_TEXT_CAP } from '@/src/hooks/useLargeText';
import { useTheme } from '@/src/hooks/useTheme';
import { t, type TKey } from '@/src/i18n';
import { FADE_IN } from '@/src/theme/motion';

/** The formats a button toggles; its command has the same name. */
type ToggleFormat = Exclude<Format, 'link'>;

type FormatButton = { format: ToggleFormat; symbol: SFSymbol; label: TKey };

/** The first row, before attach and dictate. */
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

/** Half the gap: in the full row no tap falls between two keys. 40 pt, 44 pt to touch. */
const BUTTON_SLOP = { top: 4, bottom: 4, left: 2, right: 2 };

type Props = {
  state: FormatState;
  exec: EntryEditorHandle['exec'];
  /** An attach runs: the attach button waits. */
  adding: boolean;
  /** The attach button: the screen shows the menu, which outlives this bar (it takes the editor's focus). */
  onAttach: () => void;
  /** A dictation runs: its key stays down, and ends it. */
  dictating: boolean;
  /** No dictation can start now: its key waits. */
  dictateDisabled: boolean;
  onDictate: () => void;
  /** Right before the prompt for a link's address opens. */
  onEditLink: () => void;
  /** Any field's: with another one's, the bar stands on the keyboard too. */
  keyboardUp: boolean;
};

/**
 * The formatting bar, a panel that floats above the keyboard while the
 * editor is focused, and at the bottom of the screen while an attach runs or the
 * dictation's bar shows without the keyboard. The key of a format that is on stays down. Its
 * keys are `Slab`s, which never become first responder, so a press
 * leaves the WebView focused (and its keyboard up) and only sends `exec`.
 * `toolbar-more` swaps the commands beside it for the remaining ones, so
 * nothing scrolls sideways; it is last in both rows and stays under the finger.
 */
export function EditorToolbar(props: Props) {
  const { state, exec } = props;
  const [more, setMore] = useState(false);

  /** An empty value removes the link. Either way the first row comes back. */
  const setLink = (href: string) => {
    exec('setLink', href);
    setMore(false);
  };

  const editLink = () => {
    // Ends a dictation: its text would move the selection that the link is meant for.
    props.onEditLink();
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

  const formats = more ? MORE : PRIMARY;
  return (
    // It fades in as the keyboard comes up under it.
    <Animated.View entering={FADE_IN}>
      <View style={[styles.root, !state.focused && !props.keyboardUp && styles.atBottom]}>
        <View style={styles.panel}>
          {formats.map((button) => (
            <ToolbarButton
              key={button.format}
              testID={`toolbar-${button.format}`}
              symbol={button.symbol}
              label={t(button.label)}
              selected={state.active[button.format]}
              onPress={() => exec(button.format)}
            />
          ))}
          {more ? (
            <ToolbarButton
              testID="toolbar-link"
              symbol="link"
              label={t('editor:bubble.link')}
              selected={state.active.link}
              onPress={editLink}
            />
          ) : (
            <>
              <AttachButton adding={props.adding} onPress={props.onAttach} />
              <ToolbarButton
                testID="toolbar-dictate"
                symbol="mic"
                label={t('editor:dictation.start')}
                selected={props.dictating}
                disabled={props.dictateDisabled}
                onPress={props.onDictate}
              />
            </>
          )}
          <ToolbarButton
            testID="toolbar-more"
            symbol="ellipsis"
            label={t('mobile.toolbar.more')}
            selected={more}
            onPress={() => setMore(!more)}
          />
          <View style={styles.done}>
            <DoneButton onPress={() => exec('blur')} />
          </View>
        </View>
      </View>
    </Animated.View>
  );
}

function ToolbarButton(props: {
  testID: string;
  symbol: SFSymbol;
  label: string;
  selected: boolean;
  disabled?: boolean;
  onPress: () => void;
}) {
  const { theme } = useTheme();
  const slab = props.selected ? 'toggled' : 'raised';
  return (
    <Slab
      variant={slab}
      small
      shape="chip"
      testID={props.testID}
      accessibilityLabel={props.label}
      accessibilityState={{ selected: props.selected }}
      disabled={props.disabled}
      hitSlop={BUTTON_SLOP}
      onPress={props.onPress}
      style={styles.button}
      faceStyle={styles.face}
    >
      <SymbolView
        name={props.symbol}
        tintColor={theme.material.slab[slab].label}
        size={theme.symbol.sm}
      />
    </Slab>
  );
}

/** Dims at once while an attach runs; the spinner comes after a moment, in the same slot. */
function AttachButton(props: { adding: boolean; onPress: () => void }) {
  const { theme } = useTheme();
  const { adding } = props;
  const spinner = useDelayed(adding);
  const tint = theme.material.slab.raised.label;
  return (
    <Slab
      variant="raised"
      small
      shape="chip"
      testID="toolbar-attach"
      accessibilityLabel={adding ? t('mobile.media.adding') : t('mobile.media.attach')}
      accessibilityState={{ disabled: adding, busy: adding }}
      disabled={adding}
      hitSlop={BUTTON_SLOP}
      onPress={props.onPress}
      style={styles.button}
      faceStyle={styles.face}
    >
      {spinner ? (
        <Spinner color={tint} />
      ) : (
        <SymbolView name="photo.badge.plus" tintColor={tint} size={theme.symbol.sm} />
      )}
    </Slab>
  );
}

/** A small primary `ActionButton`, but its label stops growing while the keys still have room. */
function DoneButton(props: { onPress: () => void }) {
  const { theme } = useTheme();
  const label = t('mobile.done');
  return (
    <Slab
      variant="primary"
      small
      testID="toolbar-done"
      accessibilityLabel={label}
      hitSlop={4}
      onPress={props.onPress}
      faceStyle={styles.doneFace}
    >
      <View style={styles.doneContent}>
        <Text
          style={[styles.doneLabel, { color: theme.material.slab.primary.label }]}
          maxFontSizeMultiplier={CONTROL_TEXT_CAP}
        >
          {label}
        </Text>
      </View>
    </Slab>
  );
}

const styles = StyleSheet.create((theme, rt) => ({
  root: {
    paddingTop: theme.space(1),
    paddingBottom: theme.space(2),
    paddingHorizontal: theme.space(3),
  },
  // No keyboard under it: keep it above the home indicator.
  atBottom: {
    paddingBottom: rt.insets.bottom,
  },
  // Seven keys and "Done" fit 430 pt; the keys shrink evenly on a narrower
  // phone or beside a larger "Done".
  panel: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    gap: theme.space(1),
    paddingTop: theme.space(2),
    paddingBottom: theme.space(1.5),
    paddingHorizontal: theme.space(2),
    borderRadius: theme.shape.panel,
    ...theme.material.bar,
  },
  button: {
    flex: 1,
    maxWidth: theme.control.iconSmall,
  },
  // As high as it is wide: a circle on a narrow phone too.
  face: {
    width: '100%',
    aspectRatio: 1,
  },
  done: {
    flexShrink: 0,
  },
  doneFace: {
    minHeight: theme.control.sm,
    paddingVertical: theme.space(2),
    paddingHorizontal: theme.space(4),
  },
  doneContent: {
    flexShrink: 1,
    flexDirection: 'row',
    alignItems: 'center',
  },
  doneLabel: {
    flexShrink: 1,
    textAlign: 'center',
    ...theme.type.buttonSmall,
    top: theme.textDrop.md,
  },
}));
