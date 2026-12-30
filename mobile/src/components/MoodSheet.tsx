import { Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { Emotion } from '@/modules/memlore-core';
import { ActionButton } from '@/src/components/ActionButton';
import { Sheet } from '@/src/components/ui/Sheet';
import { Slab } from '@/src/components/ui/Slab';
import { t } from '@/src/i18n';
import { EMOTION_EMOJI, EMOTIONS } from '@/src/lib/emotions';

/** The entry's mood: three big round faces, and a way back to none. A tap on one is the answer. */
export function MoodSheet(props: {
  visible: boolean;
  selected: Emotion | null;
  onSelect: (emotion: Emotion | null) => void;
  onClose: () => void;
}) {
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
