import { SymbolView } from 'expo-symbols';
import { Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { Emotion } from '@/modules/memlore-core';
import { useTheme } from '@/src/hooks/useTheme';
import { t } from '@/src/i18n';
import { EMOTION_EMOJI } from '@/src/lib/emotions';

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
  const { theme } = useTheme();
  const { journal, emotion } = props;
  return (
    <View style={styles.line}>
      <Text style={styles.when}>{props.when}</Text>
      {journal ? (
        <>
          <View style={[styles.dot, { backgroundColor: journal.color }]} />
          <Text style={styles.journal} numberOfLines={1}>
            {journal.name}
          </Text>
        </>
      ) : null}
      <View style={styles.marks}>
        {props.favorite ? (
          <SymbolView
            accessibilityLabel={t('editor:entry_card.favorite_aria')}
            name="star.fill"
            tintColor={theme.material.star}
            size={15}
          />
        ) : null}
        {emotion ? (
          <Text
            accessibilityLabel={t('editor:entry_card.mood_aria', {
              mood: t(`editor:emotion.${emotion}`),
            })}
            allowFontScaling={false}
            style={styles.mood}
          >
            {EMOTION_EMOJI[emotion]}
          </Text>
        ) : null}
      </View>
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
  dot: {
    width: theme.space(2),
    height: theme.space(2),
    borderRadius: theme.space(1),
  },
  journal: {
    flexShrink: 1,
    ...theme.type.caption,
    top: theme.textDrop.sm,
    color: theme.colors.fgMuted,
  },
  // At the line's end; as high with nothing in it, so all rows are.
  marks: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(1.5),
    minHeight: theme.space(6),
    marginLeft: 'auto',
  },
  mood: {
    fontSize: 18,
    lineHeight: 24,
  },
}));
