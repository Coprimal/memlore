import {
  ScrollView,
  StyleSheet as NativeStyleSheet,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';
import Animated from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import type { DictationLanguage } from '@/modules/memlore-core';
import { AccessNotice } from '@/src/components/AccessNotice';
import { Card } from '@/src/components/ui/Card';
import { IconButton } from '@/src/components/ui/IconButton';
import { NoticeBox } from '@/src/components/ui/NoticeBox';
import { Pill } from '@/src/components/ui/Pill';
import { useAnnounce } from '@/src/hooks/useAnnounce';
import type { Dictation } from '@/src/hooks/useDictation';
import { CONTROL_TEXT_CAP, useLargeText } from '@/src/hooks/useLargeText';
import { useTheme } from '@/src/hooks/useTheme';
import { t } from '@/src/i18n';
import type { DictationNotice, DictationView } from '@/src/lib/dictation';
import { tapLight } from '@/src/lib/haptics';
import { FADE_IN } from '@/src/theme/motion';

const PARTIAL_LINES = 2;

/** As the sentences take it: they put "tiếng" before it in Vietnamese. */
const languageName = (language: DictationLanguage) => t(`mobile.dictation.lang_${language}`);

/** The same where it stands alone. */
const languageLabel = (language: DictationLanguage) =>
  t('mobile.dictation.language_name', { language: languageName(language) });

function statusText({ phase, language }: DictationView): string | null {
  switch (phase) {
    case 'starting':
      return t('editor:dictation.starting');
    case 'listening':
      return t('editor:dictation.listening', { language: languageName(language) });
    case 'stopping':
      return t('editor:dictation.stopping');
    case 'downloading':
      return t('mobile.dictation.downloading');
    case 'downloaded':
      return t('editor:dictation.press_to_start');
    default:
      return null;
  }
}

/** The two refused permissions are not here: they have an `AccessNotice`. */
function noticeText(
  notice: Exclude<DictationNotice, 'mic_denied' | 'speech_denied'>,
  language: DictationLanguage,
): string {
  switch (notice) {
    case 'mic_unavailable':
      return t('mobile.voice.mic_unavailable');
    case 'speech_unavailable':
      return t('mobile.dictation.unavailable', { language: languageName(language) });
    case 'download_failed':
    case 'interrupted':
    case 'failed':
      return t(`mobile.dictation.${notice}`);
    case 'silence':
    case 'no_sound':
    case 'read_only':
    case 'privacy':
      return t(`editor:dictation.ended.${notice}`);
  }
}

/**
 * The dictation of an entry, above the editor's toolbar: what was heard and is not in the text yet,
 * and why it ended or could not start. It belongs to `useDictation` in the entry screen.
 *
 * VoiceOver says the start before the microphone opens, and nothing while it is open: the
 * microphone would hear it. So the text that was heard is never announced. Under the largest
 * text a notice scrolls, and the buttons stay.
 */
export function DictationBar(props: {
  dictation: Dictation;
  /** The bar is the screen's last row: keep it above the home indicator. */
  atBottom: boolean;
}) {
  const { theme } = useTheme();
  const { fontScale } = useWindowDimensions();
  const large = useLargeText();
  const { view, running, other, ...dictation } = props.dictation;
  const { phase, language, notice } = view;
  const status = statusText(view);
  // Under "English is not available" a chip that says "English" would not look like the way out.
  const offered = notice === 'speech_unavailable' ? other : null;
  const hint =
    phase === 'download' && notice === null
      ? t('mobile.dictation.download_hint', { language: languageName(language) })
      : null;
  // The notices do it on their own.
  useAnnounce(phase === 'listening' || phase === 'stopping' ? null : (status ?? hint));

  const lines =
    PARTIAL_LINES * theme.type.preview.lineHeight * Math.min(fontScale, CONTROL_TEXT_CAP);

  let message = null;
  if (notice === 'mic_denied') {
    message = <AccessNotice key={notice} text={t('mobile.voice.mic_denied')} />;
  } else if (notice === 'speech_denied') {
    message = <AccessNotice key={notice} text={t('mobile.dictation.speech_denied')} />;
  } else if (notice !== null) {
    message = (
      <NoticeBox
        key={notice}
        testID="dictation-notice"
        tone={notice === 'download_failed' ? 'danger' : 'warning'}
        text={noticeText(notice, language)}
        announce
      />
    );
  } else if (hint !== null) {
    message = <Text style={[styles.hint, { color: theme.colors.fgSecondary }]}>{hint}</Text>;
  }

  function stop() {
    tapLight();
    dictation.stop();
  }

  return (
    <Animated.View entering={FADE_IN} style={layers.shrink}>
      <View testID="dictation-bar" style={[styles.root, props.atBottom && styles.atBottom]}>
        <Card style={styles.card}>
          {message ? (
            <ScrollView style={styles.message} keyboardShouldPersistTaps="handled">
              {message}
            </ScrollView>
          ) : null}
          <View style={large ? styles.stacked : styles.row}>
            {status !== null ? (
              <Text
                style={[styles.status, !large && styles.fill, { color: theme.colors.fgSecondary }]}
                maxFontSizeMultiplier={CONTROL_TEXT_CAP}
              >
                {status}
              </Text>
            ) : null}
            <View style={styles.controls}>
              {other !== null ? (
                <Pill
                  testID="dictation-language"
                  label={languageLabel(offered ?? language)}
                  selected={false}
                  accessibilityLabel={t('editor:dictation.language')}
                  accessibilityValue={{ text: languageLabel(language) }}
                  accessibilityHint={
                    offered !== null
                      ? t('mobile.dictation.switch_to', { language: languageName(offered) })
                      : undefined
                  }
                  disabled={phase === 'stopping' || phase === 'downloading'}
                  onPress={() => dictation.switchLanguage(other)}
                />
              ) : null}
              {phase === 'download' ? (
                <Pill
                  testID="dictation-download"
                  label={t('mobile.dictation.download')}
                  // For its face, the primary one: it is a button, not a choice.
                  selected
                  accessibilityState={{}}
                  onPress={() => void dictation.download()}
                />
              ) : null}
              {running ? (
                <IconButton
                  testID="dictation-stop"
                  size={40}
                  variant="accent"
                  symbol="stop.fill"
                  accessibilityLabel={t('editor:dictation.stop')}
                  disabled={phase === 'stopping'}
                  onPress={stop}
                />
              ) : (
                <IconButton
                  testID="dictation-close"
                  size={40}
                  symbol="xmark"
                  accessibilityLabel={t('editor:versionHistory.close')}
                  onPress={dictation.close}
                />
              )}
            </View>
          </View>
          {running ? (
            // As high when it is empty. What does not fit leaves at the top.
            <View style={[styles.partial, { height: lines }]}>
              <Text
                testID="dictation-partial"
                style={[styles.partialText, { minHeight: lines, color: theme.colors.fg }]}
                maxFontSizeMultiplier={CONTROL_TEXT_CAP}
              >
                {view.partial}
              </Text>
            </View>
          ) : null}
        </Card>
      </View>
    </Animated.View>
  );
}

// Unistyles does not mix with an animated style in one array.
const layers = NativeStyleSheet.create({
  // With the largest text there is less room above the keyboard than a notice needs.
  shrink: { flexShrink: 1 },
});

const styles = StyleSheet.create((theme, rt) => ({
  // As wide as the toolbar under it.
  root: {
    flexShrink: 1,
    paddingTop: theme.space(1),
    paddingHorizontal: theme.space(3),
  },
  atBottom: {
    paddingBottom: rt.insets.bottom,
  },
  card: {
    flexShrink: 1,
    gap: theme.space(2),
    padding: theme.space(3),
  },
  message: {
    flexGrow: 0,
    flexShrink: 1,
  },
  hint: {
    ...theme.type.label,
  },
  row: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'flex-end',
    gap: theme.space(2),
  },
  // Large text: beside the buttons the status would have half a line.
  stacked: {
    gap: theme.space(2),
  },
  controls: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'flex-end',
    flexWrap: 'wrap',
    gap: theme.space(2),
  },
  fill: {
    flex: 1,
  },
  status: {
    ...theme.type.caption,
  },
  partial: {
    overflow: 'hidden',
    justifyContent: 'flex-end',
  },
  partialText: {
    flexShrink: 0,
    ...theme.type.preview,
  },
}));
