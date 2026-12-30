import { Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { Emotion } from '@/modules/memlore-core';
import { ActionButton } from '@/src/components/ActionButton';
import { Sheet } from '@/src/components/ui/Sheet';
import { Slab } from '@/src/components/ui/Slab';
import { useTheme } from '@/src/hooks/useTheme';
import { t } from '@/src/i18n';
import { EMOTION_EMOJI, EMOTIONS } from '@/src/lib/emotions';

/** The entry's mood: three big faces, and a way back to none. A tap on one is the answer. */
export function MoodSheet(props: {
  visible: boolean;
  selected: Emotion | null;
  onSelect: (emotion: Emotion | null) => void;
  onClose: () => void;
}) {
  const { theme } = useTheme();
  return (
    <Sheet
      testID="mood-sheet"
      visible={props.visible}
      title={t('editor:emotion.title')}
      left={{ label: t('common:confirm_dialog.cancel'), onPress: props.onClose }}
      onClose={props.onClose}
    >
      <View style={styles.faces}>
        {EMOTIONS.map((emotion) => {
          const selected = emotion === props.selected;
          const slab = selected ? 'selected' : 'raised';
          return (
            <Slab
              key={emotion}
              variant={slab}
              shape="area"
              testID={`mood-${emotion}`}
              accessibilityLabel={t(`editor:emotion.${emotion}`)}
              accessibilityState={{ selected }}
              onPress={() => props.onSelect(emotion)}
              style={styles.slab}
              faceStyle={styles.face}
            >
              <Text allowFontScaling={false} style={styles.emoji}>
                {EMOTION_EMOJI[emotion]}
              </Text>
              <Text
                numberOfLines={1}
                adjustsFontSizeToFit
                minimumFontScale={0.7}
                style={[styles.label, { color: theme.material.slab[slab].label }]}
              >
                {t(`editor:emotion.${emotion}`)}
              </Text>
            </Slab>
          );
        })}
      </View>
      {props.selected ? (
        <ActionButton
          testID="mood-clear"
          variant="ghost"
          label={t('editor:emotion.clear')}
          onPress={() => props.onSelect(null)}
        />
      ) : null}
    </Sheet>
  );
}

const styles = StyleSheet.create((theme) => ({
  faces: {
    flexDirection: 'row',
    gap: theme.space(3),
    paddingTop: theme.space(2),
  },
  slab: {
    flex: 1,
  },
  face: {
    flexDirection: 'column',
    gap: theme.space(1),
    paddingVertical: theme.space(4),
    paddingHorizontal: theme.space(1),
  },
  emoji: {
    fontSize: 44,
    lineHeight: 54,
  },
  label: {
    ...theme.type.button,
  },
}));
