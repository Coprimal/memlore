import { Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { Emotion } from '@/modules/memlore-core';
import { ActionButton } from '@/src/components/ActionButton';
import { Sheet } from '@/src/components/ui/Sheet';
import { Slab } from '@/src/components/ui/Slab';
import { useLargeText } from '@/src/hooks/useLargeText';
import { useTheme } from '@/src/hooks/useTheme';
import { t } from '@/src/i18n';
import { EMOTION_EMOJI, EMOTIONS } from '@/src/lib/emotions';

/**
 * The entry's mood: three big round faces, and a way back to none. A tap on one is the answer.
 * With large text each is a row, its name beside the face and whole.
 */
export function MoodSheet(props: {
  visible: boolean;
  selected: Emotion | null;
  onSelect: (emotion: Emotion | null) => void;
  onClose: () => void;
}) {
  const { theme } = useTheme();
  const large = useLargeText();
  return (
    <Sheet
      testID="mood-sheet"
      visible={props.visible}
      title={t('editor:emotion.title')}
      left={{ label: t('common:confirm_dialog.cancel'), onPress: props.onClose }}
      onClose={props.onClose}
    >
      <View style={[styles.faces, large && styles.rows]}>
        {EMOTIONS.map((emotion) => {
          const selected = emotion === props.selected;
          if (large) {
            const slab = selected ? 'selected' : 'raised';
            return (
              <Slab
                key={emotion}
                variant={slab}
                shape="chip"
                testID={`mood-${emotion}`}
                accessibilityLabel={t(`editor:emotion.${emotion}`)}
                accessibilityState={{ selected }}
                onPress={() => props.onSelect(emotion)}
                faceStyle={styles.rowFace}
              >
                <Text allowFontScaling={false} style={styles.emoji}>
                  {EMOTION_EMOJI[emotion]}
                </Text>
                <Text style={[styles.rowLabel, { color: theme.material.slab[slab].label }]}>
                  {t(`editor:emotion.${emotion}`)}
                </Text>
              </Slab>
            );
          }
          return (
            <View key={emotion} style={styles.option}>
              <Slab
                variant={selected ? 'selected' : 'raised'}
                shape="chip"
                testID={`mood-${emotion}`}
                accessibilityLabel={t(`editor:emotion.${emotion}`)}
                accessibilityState={{ selected }}
                // Down over its label, and halfway to the next one.
                hitSlop={LABEL_SLOP}
                onPress={() => props.onSelect(emotion)}
                faceStyle={styles.face}
              >
                <Text allowFontScaling={false} style={styles.emoji}>
                  {EMOTION_EMOJI[emotion]}
                </Text>
              </Slab>
              {/* The circle says it to VoiceOver, and takes the tap. */}
              <View pointerEvents="none" accessibilityElementsHidden style={styles.name}>
                <Text
                  numberOfLines={1}
                  adjustsFontSizeToFit
                  minimumFontScale={0.7}
                  style={[styles.label, selected && styles.labelSelected]}
                >
                  {t(`editor:emotion.${emotion}`)}
                </Text>
              </View>
            </View>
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

const LABEL_SLOP = { bottom: 36, left: 8, right: 8 };

const styles = StyleSheet.create((theme) => ({
  faces: {
    flexDirection: 'row',
    gap: theme.space(3),
    paddingTop: theme.space(2),
  },
  rows: {
    flexDirection: 'column',
  },
  // The whole row is pressed, so the name needs no slop of its own.
  rowFace: {
    gap: theme.space(3),
    minHeight: theme.control.mood,
    paddingVertical: theme.space(2),
    paddingHorizontal: theme.space(6),
  },
  rowLabel: {
    flex: 1,
    ...theme.type.button,
    top: theme.textDrop.md,
  },
  option: {
    flex: 1,
    alignItems: 'center',
    gap: theme.space(2),
  },
  face: {
    width: theme.control.mood,
    height: theme.control.mood,
  },
  name: {
    alignSelf: 'stretch',
  },
  emoji: {
    fontSize: 44,
    lineHeight: 54,
  },
  label: {
    textAlign: 'center',
    ...theme.type.button,
    color: theme.colors.fgSecondary,
  },
  labelSelected: {
    color: theme.colors.accentText,
  },
}));
