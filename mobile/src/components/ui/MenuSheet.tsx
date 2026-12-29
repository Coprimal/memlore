import type { SFSymbol } from 'expo-symbols';
import { useRef } from 'react';
import { Platform } from 'react-native';

import { t } from '@/src/i18n';
import type { DiscHue } from '@/src/theme/discHues';

import { Card } from './Card';
import { ListRow } from './ListRow';
import { Sheet } from './Sheet';

export type MenuItem = {
  label: string;
  symbol: SFSymbol;
  /** `danger` for what cannot be undone. Defaults to the hue of the symbol's meaning. */
  hue?: DiscHue;
  onPress: () => void;
};

export type Menu = { title: string; items: readonly MenuItem[] };

/**
 * A menu of actions in a sheet. Build `menu` when it opens and keep it in
 * state: a refresh while it is up must not change a row under the finger.
 * A tapped row runs once the sheet has gone (iOS): an alert, a screen or
 * another sheet shown while it is still leaving may never appear.
 */
export function MenuSheet(props: { testID: string; menu: Menu | null; onClose: () => void }) {
  const { menu } = props;
  // The rows stay while the sheet fades away.
  const shown = useRef(menu);
  if (menu) shown.current = menu;
  const chosen = useRef<(() => void) | null>(null);

  function run() {
    const then = chosen.current;
    chosen.current = null;
    then?.();
  }

  function choose(item: MenuItem) {
    chosen.current = item.onPress;
    props.onClose();
    if (Platform.OS !== 'ios') run();
  }

  return (
    <Sheet
      testID={props.testID}
      visible={menu !== null}
      title={shown.current?.title ?? ''}
      right={{ label: t('editor:versionHistory.close'), onPress: props.onClose }}
      onClose={props.onClose}
      onDismissed={run}
    >
      <Card>
        {shown.current?.items.map((item, index) => (
          <ListRow
            key={item.label}
            symbol={item.symbol}
            hue={item.hue}
            label={item.label}
            first={index === 0}
            // It acts here: no chevron.
            checked={false}
            onPress={() => choose(item)}
          />
        ))}
      </Card>
    </Sheet>
  );
}
