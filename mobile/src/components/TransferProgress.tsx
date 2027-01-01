import { useEffect, useState } from 'react';
import { Text, View } from 'react-native';
import Animated, { useAnimatedStyle, useSharedValue, withTiming } from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import { ActionButton } from '@/src/components/ActionButton';
import { FormCard } from '@/src/components/ui/FormCard';
import { Spinner } from '@/src/components/ui/Spinner';
import { useAnnounce } from '@/src/hooks/useAnnounce';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useReduceMotion } from '@/src/hooks/useReduceMotion';
import { useTheme } from '@/src/hooks/useTheme';
import { t } from '@/src/i18n';
import { transferPercent } from '@/src/lib/transfer';
import { STATE } from '@/src/theme/motion';

/**
 * A running export or import: what it does, how far it is and Stop. Without a number yet
 * (`preparing`, no total) a spinner stands in its place, as after Stop, which a download can keep
 * waiting for minutes.
 */
export function TransferProgress(props: {
  label: string;
  done: number;
  total: number;
  preparing: boolean;
  onStop: () => void;
}) {
  // The tap shows at once. Mounted anew for each job.
  const [stopped, setStopped] = useState(false);
  const percent = props.preparing ? null : transferPercent(props.done, props.total);
  const waiting = stopped || percent === null;
  const spinner = useDelayed(waiting);
  // The start only: the bar has the number, for whoever asks.
  useAnnounce(props.label);

  function stop() {
    setStopped(true);
    props.onStop();
  }

  return (
    <FormCard>
      <View style={styles.head}>
        <Text style={styles.label}>{props.label}</Text>
        {waiting ? null : <Text style={styles.number}>{`${percent}%`}</Text>}
        {spinner ? <Spinner /> : null}
      </View>
      <Bar label={props.label} percent={percent} />
      <ActionButton
        testID="transfer-stop"
        variant="secondary"
        size="lg"
        label={t('mobile.transfer.cancel_job')}
        disabled={stopped}
        onPress={stop}
      />
    </FormCard>
  );
}

function Bar({ label, percent }: { label: string; percent: number | null }) {
  const { theme } = useTheme();
  const reduceMotion = useReduceMotion();
  const target = percent ?? 0;
  const filled = useSharedValue(target);

  useEffect(() => {
    filled.set(reduceMotion ? target : withTiming(target, STATE));
  }, [target]);

  const slide = useAnimatedStyle(() => ({
    transform: [{ translateX: `${filled.get() - 100}%` }],
  }));

  return (
    <View
      accessible
      accessibilityRole="progressbar"
      accessibilityLabel={label}
      accessibilityValue={percent === null ? undefined : { min: 0, max: 100, now: percent }}
      style={styles.track}
    >
      <Animated.View style={slide}>
        {/* From the live theme, as in `Slab`. */}
        <View style={[styles.fill, theme.material.toggle.trackOn]} />
      </Animated.View>
    </View>
  );
}

const styles = StyleSheet.create((theme) => ({
  // As high with the number as with the spinner.
  head: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(3),
    minHeight: theme.space(6),
  },
  label: {
    flex: 1,
    ...theme.type.label,
    color: theme.colors.fg,
  },
  number: {
    ...theme.type.label,
    fontVariant: ['tabular-nums'],
    color: theme.colors.fgSecondary,
  },
  track: {
    ...theme.material.toggle.track,
    height: theme.space(2),
    overflow: 'hidden',
    borderRadius: theme.shape.chip,
  },
  fill: {
    height: theme.space(2),
    borderRadius: theme.shape.chip,
  },
}));
