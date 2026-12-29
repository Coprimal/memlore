import type { SFSymbol } from 'expo-symbols';
import { useReducer, useRef } from 'react';
import { Platform } from 'react-native';

import { useLockSession } from '@/src/hooks/useLockSession';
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
 * another sheet shown while it is still leaving may never appear. It does not
 * run if the lock session has changed since the menu opened.
 */
export function MenuSheet(props: { testID: string; menu: Menu | null; onClose: () => void }) {
  const { menu } = props;
  const { generation } = useLockSession();
  const [, redraw] = useReducer((n: number) => n + 1, 0);
  // The rows stay while the sheet fades away.
  const shown = useRef<{ menu: Menu; generation: number } | null>(null);
  if (menu && shown.current?.menu !== menu) shown.current = { menu, generation };
  const chosen = useRef<(() => void) | null>(null);

  function run() {
    const then = generation === shown.current?.generation ? chosen.current : null;
    chosen.current = null;
    // The title names an entry or a journal: not kept once it is off the screen.
    if (menu === null) {
      shown.current = null;
      redraw();
    }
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
      title={shown.current?.menu.title ?? ''}
      right={{ label: t('editor:versionHistory.close'), onPress: props.onClose }}
      onClose={props.onClose}
      onDismissed={run}
    >
      <Card>
        {shown.current?.menu.items.map((item, index) => (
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
