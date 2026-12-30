import { SymbolView } from 'expo-symbols';
import { Pressable, Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { Card } from '@/src/components/ui/Card';
import { SectionHeader } from '@/src/components/ui/SectionHeader';
import { setSkin, useSkin } from '@/src/hooks/useSkin';
import { useTheme } from '@/src/hooks/useTheme';
import { t, type TKey } from '@/src/i18n';
import { type Skin, SKINS } from '@/src/lib/skin';
import { SKIN_THEMES } from '@/src/theme/unistyles';

/** Onyx is only the phone's: the desktop has no name for it. */
const LABELS: Record<Skin, TKey> = {
  clay: 'settings:appearance.design_system.clay.label',
  clean: 'settings:appearance.design_system.clean.label',
  signature: 'settings:appearance.design_system.signature.label',
  onyx: 'mobile.design_system_onyx',
};

/** The app's look: Clay, Clean, Signature or Onyx, each shown as it is in the phone's light or dark. */
export function AppearancePanel() {
  const selected = useSkin();
  return (
    <View>
      <SectionHeader title={t('settings:categories.appearance.label')} symbol="paintpalette.fill" />
      <Card style={styles.card}>
        <View
          accessibilityLabel={t('settings:appearance.design_system.radiogroup_label')}
          style={styles.tiles}
        >
          {SKINS.map((skin) => (
            <SkinTile
              key={skin}
              skin={skin}
              selected={skin === selected}
              onPress={() => {
                if (skin !== selected) setSkin(skin);
              }}
            />
          ))}
        </View>
        <Text style={styles.hint}>{t('mobile.design_system_hint')}</Text>
      </Card>
    </View>
  );
}

function SkinTile(props: { skin: Skin; selected: boolean; onPress: () => void }) {
  const { theme } = useTheme();
  return (
    <Pressable
      testID={`design-system-${props.skin}`}
      accessibilityRole="radio"
      accessibilityLabel={t(LABELS[props.skin])}
      accessibilityState={{ selected: props.selected }}
      onPress={props.onPress}
      style={({ pressed }) => [styles.tile, pressed && styles.pressed]}
    >
      {/* Its own view: iOS draws a view's inner ring over what is in it. */}
      <View style={[styles.plate, props.selected && styles.plateSelected]} />
      <SkinPreview skin={props.skin} />
      <Text
        numberOfLines={1}
        adjustsFontSizeToFit
        minimumFontScale={0.7}
        style={[styles.label, props.selected && styles.labelSelected]}
      >
        {t(LABELS[props.skin])}
      </Text>
      {props.selected ? (
        <View style={styles.check}>
          <SymbolView name="checkmark" tintColor={theme.colors.fgInverse} size={12} />
        </View>
      ) : null}
    </Pressable>
  );
}

/** A screen of that skin in small, from its own theme: the canvas, a card with an entry, a main button. */
function SkinPreview({ skin }: { skin: Skin }) {
  const { rt } = useTheme();
  const { colors, material, shape, type } = SKIN_THEMES[skin][rt.themeName ?? 'light'];
  const { face, lip, label } = material.slab.primary;
  const button = { borderRadius: Math.min(shape.control * SCALE, BUTTON / 2) };
  return (
    <View style={[styles.canvas, { backgroundColor: colors.page }]}>
      <View style={[styles.sample, material.panel, { borderRadius: shape.panel * SCALE }]}>
        <Text
          allowFontScaling={false}
          style={[styles.letters, { color: colors.fg, fontFamily: type.button.fontFamily }]}
        >
          Aa
        </Text>
        <View style={[styles.line, { backgroundColor: colors.fgMuted }]} />
        <View style={[styles.line, styles.lineShort, { backgroundColor: colors.fgMuted }]} />
      </View>
      <View>
        {lip ? <View style={[styles.lip, button, lip]} /> : null}
        <View style={[styles.button, button, face]}>
          <View style={[styles.buttonLabel, { backgroundColor: label }]} />
        </View>
      </View>
    </View>
  );
}

/** Of the preview's corners, and the height of its button. */
const SCALE = 0.45;
const BUTTON = 22;

const styles = StyleSheet.create((theme) => ({
  card: {
    gap: theme.space(4),
    padding: theme.layout.card,
  },
  // Two by two.
  tiles: {
    flexDirection: 'row',
    flexWrap: 'wrap',
    gap: theme.space(3),
  },
  // The ring of the selected one takes no room, so nothing moves with the choice.
  tile: {
    flexBasis: '40%',
    flexGrow: 1,
    gap: theme.space(1.5),
    padding: theme.space(2),
  },
  plate: {
    ...StyleSheet.absoluteFill,
    borderRadius: theme.shape.tile + theme.space(1),
    ...theme.material.tile.rest,
  },
  plateSelected: theme.material.tile.selected,
  pressed: {
    opacity: 0.6,
  },
  // Its corners follow the tile's.
  canvas: {
    gap: theme.space(2.5),
    overflow: 'hidden',
    padding: theme.space(2),
    paddingBottom: theme.space(3),
    borderRadius: theme.shape.tile - theme.space(1),
  },
  sample: {
    gap: theme.space(1),
    padding: theme.space(2),
  },
  letters: {
    fontSize: 15,
    fontWeight: '600',
    lineHeight: 20,
  },
  line: {
    height: 3,
    borderRadius: theme.shape.chip,
    opacity: 0.5,
  },
  lineShort: {
    width: '65%',
  },
  button: {
    height: BUTTON,
    alignItems: 'center',
    justifyContent: 'center',
  },
  lip: {
    ...StyleSheet.absoluteFill,
    top: 2,
    bottom: -2,
  },
  buttonLabel: {
    width: '40%',
    height: 3,
    borderRadius: theme.shape.chip,
  },
  label: {
    textAlign: 'center',
    ...theme.type.label,
    top: theme.textDrop.sm,
    color: theme.colors.fgSecondary,
  },
  labelSelected: {
    color: theme.colors.accentText,
  },
  // On the tile's corner.
  check: {
    position: 'absolute',
    top: -theme.space(1.5),
    right: -theme.space(1.5),
    width: theme.space(5.5),
    height: theme.space(5.5),
    alignItems: 'center',
    justifyContent: 'center',
    borderRadius: theme.shape.chip,
    backgroundColor: theme.colors.accent,
  },
  hint: {
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
}));
