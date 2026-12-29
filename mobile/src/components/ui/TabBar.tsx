import type { BottomTabBarProps } from 'expo-router/js-tabs';
import { type SFSymbol, SymbolView } from 'expo-symbols';
import { Text, View } from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

import { Slab } from './Slab';

export type TabSymbols = { rest: SFSymbol; selected: SFSymbol };

/**
 * The tab bar: a clay panel that floats over the tabs, with the selected tab
 * as a raised chip in it. The screens run under it, down to the bottom edge:
 * each leaves `theme.tabBarRoom` under its last row. The keyboard covers it
 * (no tab has a field of its own: those are in sheets).
 */
export function TabBar(props: BottomTabBarProps & { symbols: Record<string, TabSymbols> }) {
  const { state, descriptors, emitter, navigateToTab } = props;
  const { theme } = useUnistyles();
  return (
    <View pointerEvents="box-none" style={styles.root}>
      <View pointerEvents="none" style={styles.fade} />
      <View style={styles.bar}>
        <View pointerEvents="none" style={styles.lip} />
        <View role="tablist" style={styles.panel}>
          {state.routes.map((route, index) => {
            const selected = index === state.index;
            const { options } = descriptors[route.key];
            const label = options.title ?? route.name;
            const symbols = props.symbols[route.name];
            return (
              <Slab
                key={route.key}
                testID={options.tabBarButtonTestID}
                variant={selected ? 'secondary' : 'ghost'}
                small
                shape="chip"
                accessibilityLabel={`${label}, tab, ${index + 1} of ${state.routes.length}`}
                accessibilityState={{ selected }}
                // The label does not grow with the text size: a long press shows it large.
                accessibilityShowsLargeContentViewer
                accessibilityLargeContentTitle={label}
                onPress={() => {
                  const event = emitter.emit({
                    type: 'tabPress',
                    target: route.key,
                    canPreventDefault: true,
                  });
                  if (!selected && !event.defaultPrevented) navigateToTab(route.key);
                }}
                onLongPress={() => emitter.emit({ type: 'tabLongPress', target: route.key })}
                style={styles.tab}
                faceStyle={styles.face}
              >
                <SymbolView
                  name={selected ? symbols.selected : symbols.rest}
                  tintColor={selected ? theme.colors.accentText : theme.colors.fgMuted}
                  size={theme.symbol.md}
                />
                <Text
                  allowFontScaling={false}
                  numberOfLines={1}
                  // From the live theme, as in `Slab`. Never the accent: under 4.5:1 on the dark slab.
                  style={[
                    styles.label,
                    { color: selected ? theme.colors.fg : theme.colors.fgMuted },
                  ]}
                >
                  {label}
                </Text>
              </Slab>
            );
          })}
        </View>
      </View>
    </View>
  );
}

const styles = StyleSheet.create((theme, rt) => ({
  root: {
    position: 'absolute',
    left: 0,
    right: 0,
    bottom: 0,
    paddingBottom: theme.tabBarBottom(rt.insets.bottom),
    paddingHorizontal: theme.layout.gutter,
  },
  // The rows go out softly beside and under the bar.
  fade: {
    ...StyleSheet.absoluteFill,
    top: -theme.space(4),
    experimental_backgroundImage: theme.clay.fadeUp,
  },
  bar: {
    paddingBottom: theme.rise.md,
  },
  lip: {
    ...StyleSheet.absoluteFill,
    top: theme.rise.md,
    borderRadius: theme.shape.chip,
    ...theme.clay.panelLip,
  },
  panel: {
    flexDirection: 'row',
    height: theme.tabBar.height,
    padding: theme.tabBar.padding,
    borderRadius: theme.shape.chip,
    ...theme.clay.panel,
  },
  tab: {
    flex: 1,
    // Also under a flat tab, so nothing moves when it is selected.
    paddingBottom: theme.rise.sm,
  },
  face: {
    flexDirection: 'column',
  },
  label: {
    ...theme.type.tab,
    // Baloo 2 sits high in its line.
    top: theme.space(0.25),
  },
}));
