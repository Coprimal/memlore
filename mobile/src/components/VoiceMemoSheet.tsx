import { useEffect, useRef } from 'react';
import { Alert, Text, useWindowDimensions, View } from 'react-native';
import Animated, { LayoutAnimationConfig } from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import { AccessNotice } from '@/src/components/AccessNotice';
import { ActionButton } from '@/src/components/ActionButton';
import { Card } from '@/src/components/ui/Card';
import { IconButton } from '@/src/components/ui/IconButton';
import { LevelMeter } from '@/src/components/ui/LevelMeter';
import { NoticeBox } from '@/src/components/ui/NoticeBox';
import { Sheet } from '@/src/components/ui/Sheet';
import { useAnnounce } from '@/src/hooks/useAnnounce';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useLargeText } from '@/src/hooks/useLargeText';
import { useTheme } from '@/src/hooks/useTheme';
import { tellAlreadySaved, type VoiceMemo } from '@/src/hooks/useVoiceMemo';
import { t } from '@/src/i18n';
import { success, tapLight } from '@/src/lib/haptics';
import { clockParts, formatClock, MEMO_MAX_MINUTES, type MemoView } from '@/src/lib/voiceMemo';
import { FADE_IN } from '@/src/theme/motion';
import { typeCap } from '@/src/theme/unistyles';

function spokenTime(seconds: number): string {
  return t('mobile.voice.time_spoken', clockParts(seconds));
}

/** Nothing to record, hear or read: the sheet is about to start, or about to close. */
function isBlank({ phase, error }: MemoView): boolean {
  return phase === 'idle' && error !== 'denied' && error !== 'unavailable';
}

/** What VoiceOver says by itself. The notices of `idle` do it on their own, and the clock is never read out. */
function announcement(view: MemoView): string | null {
  switch (view.phase) {
    case 'recording':
      return t('editor:voice_memo.recording');
    case 'paused':
      // The microphone was not given back. `denied` has a notice that speaks for itself.
      if (view.error === 'unavailable') return t('mobile.voice.mic_unavailable');
      if (view.error === 'denied') return null;
      return t(view.reason === 'interrupted' ? 'mobile.voice.interrupted' : 'mobile.voice.paused');
    case 'preview':
      if (view.error === 'save_failed') return t('mobile.voice.save_failed');
      return view.reason === 'capped'
        ? t('mobile.voice.capped', { minutes: MEMO_MAX_MINUTES })
        : null;
    default:
      return null;
  }
}

/**
 * Records a voice memo for an entry, plays it back, saves or discards it. The recording belongs
 * to `useVoiceMemo` in the entry screen, which starts it as it opens the sheet and closes the
 * sheet once the memo is saved or lost. The sheet closes itself only when the user leaves it:
 * with nothing recorded, or after they agreed to discard what is.
 */
export function VoiceMemoSheet(props: { visible: boolean; memo: VoiceMemo; onClose: () => void }) {
  const { visible, memo, onClose } = props;
  const { view } = memo;
  const starting = visible && view.phase === 'starting';
  const saved = view.phase === 'idle' && view.reason === 'saved';
  const spinner = useDelayed(starting || (visible && view.phase === 'saving'));

  // Here and not in the sheet, whose content is gone once it has closed.
  let message = visible ? announcement(view) : null;
  if (saved) message = t('mobile.voice.saved');
  useAnnounce(message);

  // Started from the entry's menu or from here.
  useEffect(() => {
    if (starting) tapLight();
  }, [starting]);

  // Only after a tap on Save: a memo is also saved while the app is away.
  const saveTapped = useRef(false);
  useEffect(() => {
    if (view.phase === 'saving') return;
    if (saved && saveTapped.current) success();
    saveTapped.current = false;
  }, [view.phase, saved]);

  // A sheet that leaves keeps its look. It closes a moment after its memo is over: what is left
  // of it takes no tap then, and goes (but for its height) if the sheet stays.
  const over = visible && isBlank(view);
  const empty = useDelayed(over);
  const look = useRef<{ open: boolean; view: MemoView | null }>({ open: false, view: null });
  // Not the memo of the last time it was open.
  if (visible && !look.current.open) look.current = { open: true, view: null };
  if (visible && !over) look.current.view = view;
  if (!visible) look.current.open = false;
  const shown = look.current.view;

  function cancel() {
    const { phase, seconds } = view;
    if (phase === 'saving') return;
    if (phase === 'idle') {
      onClose();
      return;
    }
    if (phase === 'starting') {
      // Never `discard`: until it has started, that could reach another entry's memo.
      memo.stop();
      onClose();
      return;
    }
    if (phase !== 'preview' && seconds === 0) {
      discard();
      return;
    }
    Alert.alert(t('editor:voice_memo.discard_title'), t('editor:voice_memo.discard_description'), [
      { text: t('editor:voice_memo.cancel'), style: 'cancel' },
      { text: t('editor:voice_memo.discard_confirm'), style: 'destructive', onPress: discard },
    ]);
  }

  function discard() {
    if (memo.discard()) onClose();
    // The alert can outlast its memo: a lock or the background took it. A lost one has its own notice.
    else if (memo.endReason() === 'saved') tellAlreadySaved();
  }

  function stop() {
    tapLight();
    memo.stop();
  }

  function save() {
    saveTapped.current = true;
    memo.save();
  }

  return (
    <Sheet
      testID="voice-memo-sheet"
      visible={visible}
      title={t('editor:voice_memo.title')}
      left={{
        label: t('editor:voice_memo.cancel'),
        onPress: cancel,
        testID: 'voice-memo-cancel',
        disabled: view.phase === 'saving',
      }}
      spinner={spinner}
      onClose={onClose}
      // While it leaves, as it was: the grabber of an unlocked sheet would make it taller.
      locked={(visible ? view : shown)?.phase !== 'idle'}
    >
      {shown ? (
        <View
          pointerEvents={over ? 'none' : 'auto'}
          accessibilityElementsHidden={over}
          style={empty && styles.unseen}
        >
          {shown.phase === 'idle' ? (
            <Refused view={shown} onRecord={memo.start} />
          ) : (
            <Recorder
              view={shown}
              memo={memo}
              onStop={stop}
              onSave={save}
              onDiscard={cancel}
            />
          )}
        </View>
      ) : null}
    </Sheet>
  );
}

/** Why it did not start, and what to do about it. */
function Refused(props: { view: MemoView; onRecord: () => void }) {
  if (props.view.error === 'denied') return <AccessNotice text={t('mobile.voice.mic_denied')} />;
  return (
    <View style={styles.stack}>
      <NoticeBox tone="warning" text={t('mobile.voice.mic_unavailable')} announce />
      <ActionButton
        testID="voice-memo-record"
        size="lg"
        label={t('mobile.voice.record')}
        onPress={props.onRecord}
      />
    </View>
  );
}

function Recorder(props: {
  view: MemoView;
  memo: VoiceMemo;
  onStop: () => void;
  onSave: () => void;
  onDiscard: () => void;
}) {
  const { theme } = useTheme();
  const { fontScale } = useWindowDimensions();
  const large = useLargeText();
  const { view, memo } = props;
  const { phase } = view;
  const paused = phase === 'paused';
  const saving = phase === 'saving';
  const recorded = phase === 'preview' || saving;

  let notice = null;
  if (recorded && view.error === 'save_failed') {
    notice = <NoticeBox key="failed" tone="danger" text={t('mobile.voice.save_failed')} />;
  } else if (recorded && view.reason === 'capped') {
    const text = t('mobile.voice.capped', { minutes: MEMO_MAX_MINUTES });
    notice = <NoticeBox key="capped" tone="warning" text={text} />;
  } else if (paused && view.error === 'denied') {
    notice = <AccessNotice key="denied" text={t('mobile.voice.mic_denied')} />;
  } else if (paused && view.error === 'unavailable') {
    notice = <NoticeBox key="unavailable" tone="warning" text={t('mobile.voice.mic_unavailable')} />;
  } else if (paused && view.reason === 'interrupted') {
    notice = <NoticeBox key="interrupted" tone="warning" text={t('mobile.voice.interrupted')} />;
  }

  return (
    <Card style={styles.card}>
      <View>
        {/* The label and the value are on a view: iOS gives a `Text` no value. */}
        <View
          testID="voice-memo-time"
          accessible
          accessibilityLabel={t('mobile.voice.time')}
          accessibilityValue={{ text: spokenTime(view.seconds) }}
        >
          <Text
            style={styles.time}
            maxFontSizeMultiplier={typeCap(theme.type.screenTitle.fontSize)}
            numberOfLines={1}
          >
            {formatClock(view.seconds)}
          </Text>
        </View>
        {/* As high when it is empty. */}
        <View style={{ minHeight: theme.type.label.lineHeight * fontScale }}>
          {phase === 'recording' || paused ? (
            <Text style={styles.state}>
              {t(paused ? 'mobile.voice.paused' : 'editor:voice_memo.recording')}
            </Text>
          ) : null}
          {recorded && view.playing ? (
            <Text
              accessibilityLabel={spokenTime(view.position)}
              style={[styles.state, styles.figures]}
            >
              {`${formatClock(view.position)} / ${formatClock(view.seconds)}`}
            </Text>
          ) : null}
        </View>
      </View>
      {/* The recorder comes with the sheet; what was recorded fades in after it. */}
      <LayoutAnimationConfig skipEntering>
        <Animated.View key={recorded ? 'recorded' : 'recorder'} entering={FADE_IN}>
          {recorded ? (
            <View style={styles.stack}>
              <View style={styles.controls}>
                <IconButton
                  testID="voice-memo-play"
                  size={64}
                  symbol={view.playing ? 'pause.fill' : 'play.fill'}
                  accessibilityLabel={t(
                    view.playing ? 'mobile.voice.pause_playback' : 'mobile.voice.play',
                  )}
                  disabled={saving}
                  onPress={view.playing ? memo.pausePlayback : memo.play}
                />
              </View>
              {notice}
              <View style={large ? styles.stacked : styles.pair}>
                <View style={!large && styles.half}>
                  <ActionButton
                    testID="voice-memo-discard"
                    variant="caution"
                    size="lg"
                    symbol="trash"
                    label={t('editor:voice_memo.discard_confirm')}
                    disabled={saving}
                    onPress={props.onDiscard}
                  />
                </View>
                <View style={!large && styles.half}>
                  <ActionButton
                    testID="voice-memo-save"
                    size="lg"
                    label={t('editor:voice_memo.save')}
                    disabled={saving}
                    onPress={props.onSave}
                  />
                </View>
              </View>
            </View>
          ) : (
            <View style={styles.stack}>
              <LevelMeter level={memo.level} running={phase === 'recording'} />
              {notice}
              <View style={styles.controls}>
                <IconButton
                  testID={paused ? 'voice-memo-resume' : 'voice-memo-pause'}
                  size={64}
                  symbol={paused ? 'mic.fill' : 'pause.fill'}
                  accessibilityLabel={t(paused ? 'mobile.voice.resume' : 'mobile.voice.pause')}
                  disabled={phase === 'starting'}
                  onPress={paused ? memo.resume : memo.pause}
                />
                <IconButton
                  testID="voice-memo-stop"
                  size={64}
                  variant="accent"
                  symbol="stop.fill"
                  accessibilityLabel={t('editor:voice_memo.stop')}
                  disabled={phase === 'starting'}
                  onPress={props.onStop}
                />
              </View>
            </View>
          )}
        </Animated.View>
      </LayoutAnimationConfig>
    </Card>
  );
}

const styles = StyleSheet.create((theme) => ({
  // Not unmounted: it holds the sheet's height.
  unseen: {
    opacity: 0,
  },
  card: {
    gap: theme.space(4),
    padding: theme.layout.card,
  },
  // As `Sheet` spaces its own content.
  stack: {
    gap: theme.space(4),
  },
  time: {
    textAlign: 'center',
    ...theme.type.screenTitle,
    fontVariant: ['tabular-nums'],
    color: theme.colors.fg,
  },
  state: {
    textAlign: 'center',
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
  figures: {
    fontVariant: ['tabular-nums'],
  },
  controls: {
    flexDirection: 'row',
    justifyContent: 'center',
    gap: theme.space(6),
  },
  // Large text: side by side, each label would have half a line.
  stacked: {
    gap: theme.space(3),
  },
  pair: {
    flexDirection: 'row',
    gap: theme.space(3),
  },
  half: {
    flex: 1,
  },
}));
