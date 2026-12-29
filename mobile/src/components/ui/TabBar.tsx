import type { BottomTabBarProps } from 'expo-router/js-tabs';
import { type SFSymbol, SymbolView } from 'expo-symbols';
import { Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { Slab } from './Slab';

import { useTheme } from '@/src/hooks/useTheme';

export type TabSymbols = { rest: SFSymbol; selected: SFSymbol };

/**
 * The tab bar: a panel that floats over the tabs, or stands across the bottom of
 * the screen (`theme.tabBar.docked`). The screens run under it, down to the bottom edge:
 * each leaves `theme.tabBarRoom` under its last row. The keyboard covers it
 * (no tab has a field of its own: those are in sheets).
 */
export function TabBar(props: BottomTabBarProps & { symbols: Record<string, TabSymbols> }) {
  const { state, descriptors, emitter, navigateToTab } = props;
  const { theme } = useTheme();
  const { docked } = theme.tabBar;
  return (
    <View
      pointerEvents={docked ? 'auto' : 'box-none'}
      style={[styles.root, docked && styles.rootDocked]}
    >
      {docked ? null : <View pointerEvents="none" style={styles.fade} />}
      <View style={styles.bar}>
        {theme.material.barLip ? <View pointerEvents="none" style={styles.lip} /> : null}
        <View role="tablist" style={[styles.panel, !docked && styles.panelFloating]}>
          {state.routes.map((route, index) => {
            const selected = index === state.index;
            const { options } = descriptors[route.key];
            const label = options.title ?? route.name;
            const symbols = props.symbols[route.name];
            const slab = selected ? 'tab' : 'ghost';
            return (
              <Slab
                key={route.key}
                testID={options.tabBarButtonTestID}
                variant={slab}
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
                  // From the live theme, as in `Slab`.
                  style={[
                    styles.label,
                    { color: selected ? theme.material.slab.tab.label : theme.colors.fgMuted },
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
  rootDocked: {
    paddingHorizontal: 0,
    borderTopWidth: StyleSheet.hairlineWidth,
    borderTopColor: theme.colors.borderStrong,
    backgroundColor: theme.colors.page,
  },
  // The rows go out softly beside and under the bar.
  fade: {
    ...StyleSheet.absoluteFill,
    top: -theme.space(4),
    experimental_backgroundImage: theme.material.fadeUp,
  },
  bar: {
    paddingBottom: theme.rise.md,
  },
  lip: {
    ...StyleSheet.absoluteFill,
    top: theme.rise.md,
    borderRadius: theme.shape.chip,
    ...theme.material.barLip,
  },
  panel: {
    flexDirection: 'row',
    height: theme.tabBar.height,
    padding: theme.tabBar.padding,
  },
  panelFloating: {
    borderRadius: theme.shape.chip,
    ...theme.material.bar,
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
    top: theme.textDrop.sm,
  },
}));
