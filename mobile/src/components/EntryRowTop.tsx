import { SymbolView } from 'expo-symbols';
import type { ReactNode } from 'react';
import { Text, useWindowDimensions, View } from 'react-native';
import Animated, { LayoutAnimationConfig } from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import type { Emotion } from '@/modules/memlore-core';
import { useLargeText } from '@/src/hooks/useLargeText';
import { useReduceMotion } from '@/src/hooks/useReduceMotion';
import { useTheme } from '@/src/hooks/useTheme';
import { t } from '@/src/i18n';
import { EMOTION_EMOJI } from '@/src/lib/emotions';
import { journalChip } from '@/src/lib/journalColors';
import { FADE_IN, MARK_IN } from '@/src/theme/motion';
import { typeCap } from '@/src/theme/unistyles';

/** The lines of an entry's title and of its preview in a row with large text: whole for most, and a row stays within a screen. */
const LARGE_TITLE_LINES = 4;
const LARGE_CHIP_LINES = 3;
export const LARGE_PREVIEW_LINES = 3;

/**
 * How much a row's star, mood and lock grow with large text. They are pictures: seen well before they are as large as the text.
 * The time and the journal's name stop there too: they say where the entry belongs, and at the title's size they
 * took the first screen from the title and the preview.
 */
const MARK_CEILING = 2;

/** What a symbol of an entry's row is multiplied with: 1 until the text is large. */
export function useMarkScale(): number {
  const { fontScale } = useWindowDimensions();
  return useLargeText() ? Math.min(fontScale, MARK_CEILING) : 1;
}

/**
 * The first line of an entry's row (Entries, search, trash): when, which
 * journal, then its star and mood at the end. As high with none of these. With large text
 * each has a line of its own, and the journal's name is whole.
 */
export function EntryRowTop(props: {
  when: string;
  /** Named after the time when given. */
  journal?: { name: string; color: string };
  favorite?: boolean;
  emotion?: Emotion | null;
}) {
  const { journal, emotion } = props;
  const { theme } = useTheme();
  const large = useLargeText();
  const scale = useMarkScale();
  const disc = theme.disc.mood * scale;
  return (
    <View style={[styles.line, large && styles.lineLarge]}>
      <Text style={styles.when} maxFontSizeMultiplier={MARK_CEILING}>
        {props.when}
      </Text>
      {journal ? <JournalChip {...journal} /> : null}
      <View style={[styles.marks, large && styles.marksLarge]}>
        {/* The star animates in a row that is there, not with the row: a list mounts its rows anew. */}
        <LayoutAnimationConfig skipEntering>
          {props.favorite ? <Star /> : null}
        </LayoutAnimationConfig>
        {emotion ? (
          <View
            style={[styles.mood, large && { width: disc, height: disc, marginVertical: 0 }]}
          >
            <Text
              accessibilityLabel={t('editor:entry_card.mood_aria', {
                mood: t(`editor:emotion.${emotion}`),
              })}
              allowFontScaling={false}
              style={[styles.emoji, large && { fontSize: 16 * scale, lineHeight: 21 * scale }]}
            >
              {EMOTION_EMOJI[emotion]}
            </Text>
          </View>
        ) : null}
      </View>
    </View>
  );
}

/** The most letters of a title, and of its longest word, that still shrink to fit: iOS has no floor for it (`minimumFontScale` is not read). */
const FIT_LETTERS = 40;
const FIT_WORD = 16;

/**
 * The title of an entry's row, one line of it until the text is large. Then a short title with a
 * long word shrinks before the word is split; a long one wraps at its full size and ends in dots.
 */
export function EntryRowTitle(props: {
  title: string;
  /** The title with the words of a search marked. */
  children?: ReactNode;
}) {
  const { theme } = useTheme();
  const large = useLargeText();
  const words = props.title.split(/\s+/);
  const fits =
    props.title.length <= FIT_LETTERS && words.every((word) => word.length <= FIT_WORD);
  return (
    <Text
      style={styles.title}
      maxFontSizeMultiplier={typeCap(theme.type.rowTitle.fontSize)}
      numberOfLines={large ? (fits ? Math.min(words.length, LARGE_TITLE_LINES) : LARGE_TITLE_LINES) : 1}
      adjustsFontSizeToFit={large && fits}
    >
      {props.children ?? props.title}
    </Text>
  );
}

function Star() {
  const { theme } = useTheme();
  const scale = useMarkScale();
  const reduceMotion = useReduceMotion();
  return (
    <Animated.View entering={reduceMotion ? FADE_IN : MARK_IN}>
      <SymbolView
        accessibilityLabel={t('editor:entry_card.favorite_aria')}
        name="star.fill"
        tintColor={theme.material.star}
        size={15 * scale}
      />
    </Animated.View>
  );
}

/** The journal's name on its own colour. */
function JournalChip({ name, color }: { name: string; color: string }) {
  const { theme } = useTheme();
  const large = useLargeText();
  const { fill, ink } = journalChip(color, {
    under: theme.colors.card,
    fg: theme.colors.fg,
    tint: theme.material.ownTint,
  });
  return (
    <View style={[styles.chip, large && styles.chipLarge, { backgroundColor: fill }]}>
      <Text
        style={[styles.journal, { color: ink }]}
        maxFontSizeMultiplier={MARK_CEILING}
        numberOfLines={large ? LARGE_CHIP_LINES : 1}
      >
        {name}
      </Text>
    </View>
  );
}

const styles = StyleSheet.create((theme) => ({
  line: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(2),
  },
  lineLarge: {
    flexDirection: 'column',
    alignItems: 'flex-start',
    gap: theme.space(1),
  },
  when: {
    ...theme.type.caption,
    top: theme.textDrop.sm,
    color: theme.colors.fgMuted,
  },
  chip: {
    flexShrink: 1,
    paddingVertical: theme.space(0.5),
    paddingHorizontal: theme.space(2.25),
    borderRadius: theme.shape.chip,
  },
  // A name of several lines would stick out of a capsule's corners.
  chipLarge: {
    paddingVertical: theme.space(1),
    paddingHorizontal: theme.space(3),
    borderRadius: theme.shape.tile,
  },
  journal: {
    ...theme.type.caption,
    top: theme.textDrop.sm,
  },
  // At the line's end; as high with nothing in it, so all rows are.
  marks: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(1.5),
    minHeight: theme.space(6),
    marginLeft: 'auto',
  },
  marksLarge: {
    minHeight: 0,
    marginLeft: 0,
  },
  // Higher than the line by its margins, so a mood makes no row taller.
  mood: {
    width: theme.disc.mood,
    height: theme.disc.mood,
    alignItems: 'center',
    justifyContent: 'center',
    marginVertical: (theme.space(6) - theme.disc.mood) / 2,
    borderRadius: theme.shape.chip,
    backgroundColor: theme.material.mood,
  },
  emoji: {
    fontSize: 16,
    lineHeight: 21,
  },
  title: {
    ...theme.type.rowTitle,
    color: theme.colors.fg,
  },
}));
