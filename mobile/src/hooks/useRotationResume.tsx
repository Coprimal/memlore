import { usePathname } from 'expo-router';
import {
  createContext,
  type ReactNode,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react';

import { type AccountWork, useAccount } from '@/src/hooks/useAccount';
import { useVault } from '@/src/hooks/useVault';

/** The sheet that finishes an interrupted key change (`RotationResumeSheet`). */
export type RotationResume = {
  visible: boolean;
  /**
   * Opens the sheet. From another sheet, call it in that sheet's `onDismissed`: iOS loses
   * what is presented over a sheet that is leaving.
   */
  show: () => void;
  hide: () => void;
};

/** The calls that can leave a job behind; the sheet that made one opens this one itself. */
const KEY_CHANGES: readonly AccountWork[] = ['rotate', 'submit_reset', 'revoke'];

const RotationResumeContext = createContext<RotationResume | null>(null);

/** Mounted in `app/(app)/_layout.tsx`, behind the unlocked guard: a lock ends it. */
export function RotationResumeProvider({ children }: { children: ReactNode }) {
  const [visible, setVisible] = useState(false);
  const show = useCallback(() => setVisible(true), []);
  const hide = useCallback(() => setVisible(false), []);
  useOpenAfterUnlock(visible, show);
  const value = useMemo(() => ({ visible, show, hide }), [visible, show, hide]);
  return <RotationResumeContext.Provider value={value}>{children}</RotationResumeContext.Provider>;
}

export function useRotationResume(): RotationResume {
  const value = useContext(RotationResumeContext);
  if (value === null)
    throw new Error('useRotationResume() needs a RotationResumeProvider above it');
  return value;
}

/**
 * Opens the sheet once after the unlock that mounted the provider, if a key change was left
 * unfinished. It waits for the Face ID offer's answer, for an account call to end and for the
 * open entry to be left (its versions are pushed over it). "Later" is then for this unlock.
 */
function useOpenAfterUnlock(visible: boolean, show: () => void) {
  const { working, pendingRotation } = useAccount();
  const { offerBiometric } = useVault();
  const pathname = usePathname();
  const inEntry = pathname.startsWith('/entry/') || pathname.startsWith('/history/');
  const pending = pendingRotation !== null;
  // The one opening is used up.
  const spent = useRef(false);
  // A call from before a lock still runs: its sheet is gone, so it opens nothing itself.
  const carriedOver = useRef(working !== null);

  useEffect(() => {
    if (working === null) carriedOver.current = false;
    // A job of this session: its own sheet is still up, and iOS would lose this one.
    else if (!carriedOver.current && KEY_CHANGES.includes(working)) spent.current = true;
    if (visible) spent.current = true;
    if (spent.current || !pending || working !== null || offerBiometric || inEntry) return;
    spent.current = true;
    show();
  }, [visible, pending, working, offerBiometric, inEntry, show]);
}
