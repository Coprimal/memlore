import { SymbolView } from 'expo-symbols';
import { Text, useWindowDimensions, View } from 'react-native';
import Animated, { LayoutAnimationConfig } from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import { Slab } from '@/src/components/ui/Slab';
import { CONTROL_TEXT_CAP, useLargeText } from '@/src/hooks/useLargeText';
import { useReduceMotion } from '@/src/hooks/useReduceMotion';
import { useTheme } from '@/src/hooks/useTheme';
import { t } from '@/src/i18n';
import { tapLight } from '@/src/lib/haptics';
import { PRESET_COLORS } from '@/src/lib/journalColors';
import { FADE_IN, MARK_IN } from '@/src/theme/motion';

/**
 * A journal's colour out of the desktop's eight: round swatches that wrap, larger with large
 * text. The caller switches `selected` at once, before the choice is stored.
 */
export function ColorRow(props: {
  /** `#rrggbb` in any case; one that is not among the eight, or null, leaves every swatch off. */
  selected: string | null;
  /** Ignores presses, and looks the same: for the moment the choice takes to store. */
  disabled?: boolean;
  /** Also called for the colour that is already selected. */
  onSelect: (hex: string) => void;
}) {
  const { theme } = useTheme();
  const large = useLargeText();
  const { fontScale } = useWindowDimensions();
  const reduceMotion = useReduceMotion();
  const scale = large ? Math.min(fontScale, CONTROL_TEXT_CAP) : 1;
  const key = theme.control.icon * scale;
  const swatch = theme.disc.md * scale;
  const corner = { borderRadius: theme.shape.chip };
  const label = t('settings:journals_section.form.color_label');
  const chosen = props.selected?.toLowerCase();
  return (
    <View style={styles.group}>
      <Text style={styles.label}>{label}</Text>
      <View accessibilityRole="radiogroup" accessibilityLabel={label} style={styles.swatches}>
        {PRESET_COLORS.map(({ hex, name }) => {
          const checked = hex.toLowerCase() === chosen;
          const { base, ink } = theme.material.ownDisc(hex);
          return (
            <Slab
              key={name}
              variant="raised"
              shape="chip"
              testID={`journal-color-${name}`}
              accessibilityRole="radio"
              accessibilityLabel={t(`mobile.journal.color.${name}`)}
              // iOS does not speak the name of a group.
              accessibilityHint={label}
              accessibilityState={{ checked, disabled: props.disabled }}
              onPress={() => {
                if (props.disabled) return;
                if (!checked) tapLight();
                props.onSelect(hex);
              }}
              faceStyle={{ width: key, height: key }}
            >
              {/*
                Dark, as the purple hardly shows on the slab's face. Its own view: iOS draws a
                view's inner ring over what is in it.
              */}
              <View
                style={[
                  styles.plate,
                  corner,
                  theme.material.tile.rest,
                  checked && { boxShadow: theme.material.tile.selected.boxShadow },
                ]}
              />
              <View style={[styles.swatch, { width: swatch, height: swatch }, corner, base]}>
                {/* It animates on a tap, not as the sheet opens. */}
                <LayoutAnimationConfig skipEntering>
                  {checked ? (
                    <Animated.View entering={reduceMotion ? FADE_IN : MARK_IN}>
                      {/* Hidden: the swatch's state says it. */}
                      <SymbolView
                        accessibilityElementsHidden
                        name="checkmark"
                        tintColor={ink}
                        size={swatch / 2}
                      />
                    </Animated.View>
                  ) : null}
                </LayoutAnimationConfig>
              </View>
            </Slab>
          );
        })}
      </View>
    </View>
  );
}

const styles = StyleSheet.create((theme) => ({
  group: {
    gap: theme.space(2),
  },
  label: {
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
  swatches: {
    flexDirection: 'row',
    flexWrap: 'wrap',
    gap: theme.space(2),
  },
  plate: {
    ...StyleSheet.absoluteFill,
  },
  swatch: {
    alignItems: 'center',
    justifyContent: 'center',
  },
}));
