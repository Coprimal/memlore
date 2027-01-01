import { SymbolView } from 'expo-symbols';
import { Text, View } from 'react-native';
import Animated, { LayoutAnimationConfig } from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import type { Emotion } from '@/modules/memlore-core';
import { useReduceMotion } from '@/src/hooks/useReduceMotion';
import { useTheme } from '@/src/hooks/useTheme';
import { t } from '@/src/i18n';
import { EMOTION_EMOJI } from '@/src/lib/emotions';
import { journalChip } from '@/src/lib/journalColors';
import { FADE_IN, MARK_IN } from '@/src/theme/motion';

/**
 * The first line of an entry's row (Entries, search, trash): when, which
 * journal, then its star and mood at the end. As high with none of these.
 */
export function EntryRowTop(props: {
  when: string;
  /** Named after the time when given. */
  journal?: { name: string; color: string };
  favorite?: boolean;
  emotion?: Emotion | null;
}) {
  const { journal, emotion } = props;
  return (
    <View style={styles.line}>
      <Text style={styles.when}>{props.when}</Text>
      {journal ? <JournalChip {...journal} /> : null}
      <View style={styles.marks}>
        {/* The star animates in a row that is there, not with the row: a list mounts its rows anew. */}
        <LayoutAnimationConfig skipEntering>
          {props.favorite ? <Star /> : null}
        </LayoutAnimationConfig>
        {emotion ? (
          <View style={styles.mood}>
            <Text
              accessibilityLabel={t('editor:entry_card.mood_aria', {
                mood: t(`editor:emotion.${emotion}`),
              })}
              allowFontScaling={false}
              style={styles.emoji}
            >
              {EMOTION_EMOJI[emotion]}
            </Text>
          </View>
        ) : null}
      </View>
    </View>
  );
}

function Star() {
  const { theme } = useTheme();
  const reduceMotion = useReduceMotion();
  return (
    <Animated.View entering={reduceMotion ? FADE_IN : MARK_IN}>
      <SymbolView
        accessibilityLabel={t('editor:entry_card.favorite_aria')}
        name="star.fill"
        tintColor={theme.material.star}
        size={15}
      />
    </Animated.View>
  );
}

/** The journal's name on its own colour. */
function JournalChip({ name, color }: { name: string; color: string }) {
  const { theme } = useTheme();
  const { fill, ink } = journalChip(color, {
    under: theme.colors.card,
    fg: theme.colors.fg,
    tint: theme.material.ownTint,
  });
  return (
    <View style={[styles.chip, { backgroundColor: fill }]}>
      <Text style={[styles.journal, { color: ink }]} numberOfLines={1}>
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
}));
