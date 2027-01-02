import { SymbolView } from 'expo-symbols';
import { useState } from 'react';
import { Pressable, Text, View } from 'react-native';
import Animated, { LayoutAnimationConfig } from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import type { Emotion, Tag } from '@/modules/memlore-core';
import { DateSheet } from '@/src/components/DateSheet';
import { JournalPicker } from '@/src/components/JournalPicker';
import { MoodSheet } from '@/src/components/MoodSheet';
import { TagPicker } from '@/src/components/TagPicker';
import { IconButton } from '@/src/components/ui/IconButton';
import { Pill } from '@/src/components/ui/Pill';
import type { EntryMeta as Meta } from '@/src/hooks/useEntries';
import { CONTROL_TEXT_CAP, useLargeText } from '@/src/hooks/useLargeText';
import { useJournals } from '@/src/hooks/useOrganize';
import { useTheme } from '@/src/hooks/useTheme';
import { activeLocale, t } from '@/src/i18n';
import { EMOTION_EMOJI } from '@/src/lib/emotions';
import { tapLight } from '@/src/lib/haptics';
import { journalColors } from '@/src/lib/journalColors';
import { FADE_IN } from '@/src/theme/motion';

// Compact, so the first row fits a phone's width: the year only when it is not
// the current one.
const DATE_PARTS: Intl.DateTimeFormatOptions = {
  day: 'numeric',
  month: 'short',
  hour: 'numeric',
  minute: '2-digit',
};
const dateFormat = new Intl.DateTimeFormat(activeLocale, DATE_PARTS);
const dateWithYearFormat = new Intl.DateTimeFormat(activeLocale, {
  ...DATE_PARTS,
  year: 'numeric',
});

function formatEntryDate(unixSeconds: number): string {
  const date = new Date(unixSeconds * 1000);
  return date.getFullYear() === new Date().getFullYear()
    ? dateFormat.format(date)
    : dateWithYearFormat.format(date);
}

/** What `useEntryActions` gives the row (every action shows its change at once). */
export type EntryMetaActions = {
  setEmotion: (emotion: Emotion | null) => Promise<boolean>;
  toggleFavorite: () => Promise<boolean>;
  setDate: (unixSeconds: number) => Promise<boolean>;
  move: (journalId: string) => Promise<boolean>;
  addTag: (tag: Tag) => Promise<boolean>;
  removeTag: (tagId: string) => Promise<boolean>;
};

type Props = {
  /** null until the list's cached row or `getEntry` is known: every control is off. */
  meta: Meta | null;
  actions: EntryMetaActions;
  /** Right before the date, mood, journal or tags sheet opens. */
  onOpenSheet?: () => void;
};

type MetaSheet = 'date' | 'mood' | 'journal' | 'tags';

/**
 * The entry's meta rows under its title: date, emotion and favorite, then the
 * journal and the tags, each opening its sheet or picker.
 * Changes do not touch the document, so they stay on for a read-only entry too.
 */
export function EntryMeta({ meta, actions, onOpenSheet }: Props) {
  const { theme } = useTheme();
  const large = useLargeText();
  const { journals } = useJournals();
  const [sheet, setSheet] = useState<MetaSheet | null>(null);
  const off = meta === null;

  const emotion = meta?.emotion ?? null;
  const journalName = journals.find((j) => j.id === meta?.journalId)?.name ?? null;
  const journalColor = meta ? journalColors(journals, theme.colors).get(meta.journalId) : undefined;
  const favorite = meta?.isFavorite ?? false;

  function openSheet(next: MetaSheet) {
    onOpenSheet?.();
    setSheet(next);
  }

  return (
    <View style={styles.root}>
      <View style={styles.row}>
        <Pill
          testID="entry-date-pill"
          label={meta ? formatEntryDate(meta.entryDate) : ''}
          accessibilityLabel={t('editor:pills.date_edit_aria')}
          // The labels say what a chip does; its value is what it shows.
          accessibilityValue={meta ? { text: formatEntryDate(meta.entryDate) } : undefined}
          accessibilityState={{ disabled: off }}
          selected={false}
          disabled={off}
          onPress={() => openSheet('date')}
          // `fill`: a label too long for the line shrinks before it is cut.
          fill={large}
          style={large && styles.ownWidth}
        />
        <Pill
          testID="emotion-pill"
          label={emotion ? t(`editor:emotion.${emotion}`) : t('editor:pills.mood_add')}
          accessibilityLabel={t('editor:pills.mood_aria')}
          accessibilityValue={
            meta
              ? { text: emotion ? t(`editor:emotion.${emotion}`) : t('mobile.entry.mood_not_set') }
              : undefined
          }
          accessibilityState={{ disabled: off }}
          selected={false}
          leading={
            emotion ? (
              <Text allowFontScaling={false} style={styles.face}>
                {EMOTION_EMOJI[emotion]}
              </Text>
            ) : undefined
          }
          disabled={off}
          onPress={() => openSheet('mood')}
          fill={large}
          style={large && styles.ownWidth}
        />
        <IconButton
          testID="favorite-button"
          size={40}
          symbol={favorite ? 'star.fill' : 'star'}
          tint={favorite ? theme.material.star : undefined}
          accessibilityLabel={t(favorite ? 'editor:pills.fav_remove' : 'editor:pills.fav_add')}
          selected={favorite}
          disabled={off}
          onPress={() => {
            tapLight();
            void actions.toggleFavorite();
          }}
        />
      </View>
      <View style={styles.row}>
        <Pill
          testID="journal-pill"
          label={journalName ?? t('editor:pills.journal_aria')}
          accessibilityLabel={
            journalName
              ? t('editor:pills.journal_switch_aria', { name: journalName })
              : t('editor:pills.journal_aria')
          }
          accessibilityState={{ disabled: off }}
          selected={false}
          leading={
            journalColor ? (
              <View style={[styles.dot, { backgroundColor: journalColor }]} />
            ) : undefined
          }
          disabled={off}
          onPress={() => openSheet('journal')}
          // Not `fill`: a name has no largest length, and iOS shrinks without a floor. It ends in dots.
          style={styles.journal}
        />
        {/* A tag put on fades in; those the screen opens with come with its push. */}
        <LayoutAnimationConfig skipEntering>
          {meta?.tags.map((tag, index) => (
            <Animated.View key={tag.id} entering={FADE_IN} style={CHIP_ROOM}>
              <TagChip
                testID={`tag-pill-${index}`}
                name={tag.name}
                removeTestID={`tag-pill-remove-${index}`}
                onRemove={() => void actions.removeTag(tag.id)}
              />
            </Animated.View>
          ))}
        </LayoutAnimationConfig>
        <Pill
          testID="add-tag-button"
          label={t('editor:pills.tag_add')}
          accessibilityLabel={t('editor:pills.tag_list_aria')}
          accessibilityState={{ disabled: off }}
          selected={false}
          outline
          disabled={off}
          onPress={() => openSheet('tags')}
        />
      </View>
      {meta ? (
        <>
          <DateSheet
            visible={sheet === 'date'}
            value={meta.entryDate}
            onApply={(secs) => {
              setSheet(null);
              void actions.setDate(secs);
            }}
            onClose={() => setSheet(null)}
          />
          <MoodSheet
            visible={sheet === 'mood'}
            selected={emotion}
            onSelect={(next) => {
              tapLight();
              setSheet(null);
              void actions.setEmotion(next);
            }}
            onClose={() => setSheet(null)}
          />
          <JournalPicker
            visible={sheet === 'journal'}
            title={t('editor:pills.journal_switch_menu_aria')}
            selectedId={meta.journalId}
            onSelect={(journalId) => {
              if (journalId === null) return;
              setSheet(null);
              if (journalId !== meta.journalId) void actions.move(journalId);
            }}
            onClose={() => setSheet(null)}
          />
          <TagPicker
            visible={sheet === 'tags'}
            onClose={() => setSheet(null)}
            selectedTagIds={meta.tags.map((tag) => tag.id)}
            onAdd={(tag) => void actions.addTag(tag)}
            onRemove={(tagId) => void actions.removeTag(tagId)}
          />
        </>
      ) : null}
    </View>
  );
}

/** A long tag's name is cut at the row's width, or wraps there with large text. */
const CHIP_ROOM = { maxWidth: '100%' } as const;

/** Makes the 10 pt cross a 44 pt target, up to the next chip and no further. */
const REMOVE_HIT_SLOP = { top: 17, bottom: 17, left: 19, right: 18 };

/** A tag: a chip that is not pressed itself, with the cross that takes it off. */
function TagChip(props: {
  testID: string;
  name: string;
  removeTestID: string;
  onRemove: () => void;
}) {
  const { theme } = useTheme();
  const large = useLargeText();
  return (
    <View testID={props.testID} style={styles.tag}>
      {theme.material.slab.outline.lip ? <View style={styles.tagLip} /> : null}
      <View style={[styles.tagFace, large && styles.tagFaceLarge]}>
        <Text
          style={styles.tagName}
          // As large as the chips beside it.
          maxFontSizeMultiplier={CONTROL_TEXT_CAP}
          numberOfLines={large ? undefined : 1}
        >
          {props.name}
        </Text>
        <Pressable
          testID={props.removeTestID}
          accessibilityRole="button"
          accessibilityLabel={t('editor:pills.tag_remove', { name: props.name })}
          hitSlop={REMOVE_HIT_SLOP}
          onPress={props.onRemove}
          style={({ pressed }) => pressed && styles.removePressed}
        >
          <SymbolView name="xmark" tintColor={theme.material.slab.outline.label} size={10} />
        </Pressable>
      </View>
    </View>
  );
}

const styles = StyleSheet.create((theme, rt) => {
  return {
    root: {
      gap: theme.space(2),
      paddingTop: theme.space(2),
      paddingBottom: theme.chipRoom,
      paddingHorizontal: theme.layout.gutter,
    },
    // Wraps rather than leaving the screen: larger text, a phone under 390 pt.
    row: {
      flexDirection: 'row',
      flexWrap: 'wrap',
      alignItems: 'center',
      gap: theme.space(2),
    },
    // A long name leaves room for tags beside it; larger text needs the width.
    journal: {
      maxWidth: rt.fontScale > 1 ? '100%' : '50%',
    },
    // With large text: a `fill` chip that does not grow to the line's end.
    ownWidth: {
      flexGrow: 0,
    },
    dot: {
      width: theme.space(2.5),
      height: theme.space(2.5),
      borderRadius: theme.space(1.25),
    },
    face: {
      fontSize: 17,
      lineHeight: 22,
    },
    // The `outline` chip of `Pill`, at rest for good.
    tag: {
      maxWidth: '100%',
      paddingBottom: theme.rise.sm,
    },
    tagLip: {
      ...StyleSheet.absoluteFill,
      top: theme.rise.sm,
      borderRadius: theme.shape.chip,
      ...theme.material.slab.outline.lip,
    },
    tagFace: {
      flexDirection: 'row',
      alignItems: 'center',
      gap: theme.space(2),
      minHeight: theme.control.sm,
      paddingHorizontal: theme.space(4),
      borderRadius: theme.shape.chip,
      ...theme.material.slab.outline.face,
    },
    // `Pill`'s, which only shows once the text is higher than the chip.
    tagFaceLarge: {
      paddingVertical: theme.space(1.5),
    },
    tagName: {
      flexShrink: 1,
      ...theme.type.buttonSmall,
      top: theme.textDrop.md,
      color: theme.material.slab.outline.label,
    },
    removePressed: {
      opacity: 0.5,
    },
  };
});
