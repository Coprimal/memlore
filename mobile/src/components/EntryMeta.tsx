import { SymbolView } from 'expo-symbols';
import { useState } from 'react';
import { Pressable, Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { Emotion, Tag } from '@/modules/memlore-core';
import { DateSheet } from '@/src/components/DateSheet';
import { JournalPicker } from '@/src/components/JournalPicker';
import { MoodSheet } from '@/src/components/MoodSheet';
import { TagPicker } from '@/src/components/TagPicker';
import { IconButton } from '@/src/components/ui/IconButton';
import { Pill } from '@/src/components/ui/Pill';
import type { EntryMeta as Meta } from '@/src/hooks/useEntries';
import { useJournals } from '@/src/hooks/useOrganize';
import { useTheme } from '@/src/hooks/useTheme';
import { activeLocale, t } from '@/src/i18n';
import { EMOTION_EMOJI } from '@/src/lib/emotions';
import { journalColors } from '@/src/lib/journalColors';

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
  /** The tags are known (`getEntry` answered), so adding one can't hide one already on. */
  canAddTags: boolean;
};

/**
 * The entry's meta rows under its title: date, emotion and favorite, then the
 * journal and the tags (outlined), each opening its sheet or picker.
 * Changes do not touch the document, so they stay on for a read-only entry too.
 */
export function EntryMeta({ meta, actions, canAddTags }: Props) {
  const { theme } = useTheme();
  const { journals } = useJournals();
  const [sheet, setSheet] = useState<'date' | 'mood' | 'journal' | 'tags' | null>(null);
  const off = meta === null;

  const emotion = meta?.emotion ?? null;
  const journalName = journals.find((j) => j.id === meta?.journalId)?.name ?? null;
  const journalColor = meta ? journalColors(journals, theme.colors).get(meta.journalId) : undefined;
  const favorite = meta?.isFavorite ?? false;

  return (
    <View style={styles.root}>
      <View style={styles.row}>
        <Pill
          testID="entry-date-pill"
          label={meta ? formatEntryDate(meta.entryDate) : ''}
          accessibilityLabel={t('editor:pills.date_edit_aria')}
          accessibilityState={{ disabled: off }}
          selected={false}
          disabled={off}
          onPress={() => setSheet('date')}
        />
        <Pill
          testID="emotion-pill"
          label={emotion ? t(`editor:emotion.${emotion}`) : t('editor:pills.mood_add')}
          accessibilityLabel={t('editor:pills.mood_aria')}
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
          onPress={() => setSheet('mood')}
        />
        <IconButton
          testID="favorite-button"
          size={40}
          symbol={favorite ? 'star.fill' : 'star'}
          tint={favorite ? theme.material.star : undefined}
          accessibilityLabel={t(favorite ? 'editor:pills.fav_remove' : 'editor:pills.fav_add')}
          selected={favorite}
          disabled={off}
          onPress={() => void actions.toggleFavorite()}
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
          onPress={() => setSheet('journal')}
          style={styles.journal}
        />
        {meta?.tags.map((tag, index) => (
          <TagChip
            key={tag.id}
            testID={`tag-pill-${index}`}
            name={tag.name}
            removeTestID={`tag-pill-remove-${index}`}
            onRemove={() => void actions.removeTag(tag.id)}
          />
        ))}
        <Pill
          testID="add-tag-button"
          label={t('editor:pills.tag_add')}
          accessibilityLabel={t('editor:pills.tag_list_aria')}
          accessibilityState={{ disabled: off || !canAddTags }}
          selected={false}
          outline
          disabled={off || !canAddTags}
          onPress={() => setSheet('tags')}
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

/** Makes the 10 pt cross a 44 pt target, up to the next chip and no further. */
const REMOVE_HIT_SLOP = { top: 17, bottom: 17, left: 19, right: 18 };

/** A tag: an outline chip that is not pressed itself, with the cross that takes it off. */
function TagChip(props: {
  testID: string;
  name: string;
  removeTestID: string;
  onRemove: () => void;
}) {
  const { theme } = useTheme();
  return (
    <View testID={props.testID} style={styles.tag}>
      {theme.material.slab.outline.lip ? (
        <>
          <View style={styles.tagShadow} />
          <View style={styles.tagLip} />
        </>
      ) : null}
      <View style={styles.tagFace}>
        <Text style={styles.tagName} numberOfLines={1}>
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
  const under = {
    ...StyleSheet.absoluteFill,
    borderRadius: theme.shape.chip,
  };
  return {
    root: {
      gap: theme.space(2),
      paddingVertical: theme.space(2),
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
    dot: {
      width: theme.space(2.5),
      height: theme.space(2.5),
      borderRadius: theme.space(1.25),
    },
    face: {
      fontSize: 17,
      lineHeight: 22,
    },
    // The outline chip of `Pill`, at rest for good.
    tag: {
      maxWidth: '100%',
      paddingBottom: theme.rise.sm,
    },
    tagShadow: {
      ...under,
      bottom: theme.rise.sm,
      ...theme.material.ambientSmall,
    },
    tagLip: {
      ...under,
      top: theme.rise.sm,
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
