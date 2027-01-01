import { useEffect, useState } from 'react';

import { useSync } from '@/src/hooks/useSync';

/**
 * Whether Google Drive or iCloud Drive is connected; null until it is read. Read again with each
 * new sync status: a connect, a disconnect and the end of a sync all bring one.
 */
export function useCloudConnected(): boolean | null {
  const sync = useSync();
  const [connected, setConnected] = useState<boolean | null>(null);
  useEffect(() => {
    let stale = false;
    sync.driveStatus().then(
      (drive) => {
        if (!stale) setConnected(drive.connected);
      },
      // ERR_LOCKED shows the lock screen; any other failure keeps the last answer.
      () => {},
    );
    return () => {
      stale = true;
    };
  }, [sync.status]);
  return connected;
}
