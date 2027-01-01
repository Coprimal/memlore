import { useEffect, useRef, useState } from 'react';

import MemloreCore, { type MemloreErrorCode } from '@/modules/memlore-core';
import { useTransferJob } from '@/src/hooks/useTransfer';
import { errorCode, useVault } from '@/src/hooks/useVault';

/** The words of a picked sheet, for the caller alone; a null `error` is nothing to show. */
export type PickedPhrase = { phrase: string } | { error: MemloreErrorCode | null };

/**
 * The recovery sheet: made (`state`: `ready` with the staged PDF), previewed,
 * shared and discarded, or read back with `pick`. One per screen or sheet: the
 * file is deleted when it unmounts, and the state is idle after a lock.
 * Passwords and phrases are passed through: never stored, never logged.
 */
export function useRecoverySheet() {
  const { status } = useVault();
  // A new vault is open while its phrase is on the screen.
  const open = status === 'unlocked' || status === 'show_phrase';
  const { state, start, sharing, share, preview, discard, abandon, failureCode } =
    useTransferJob(open);
  const [picking, setPicking] = useState(false);
  // The same, for a second tap before React re-renders.
  const pickingNow = useRef(false);
  // Bumped by a lock and on unmount: words picked before it are dropped.
  const generation = useRef(0);

  useEffect(() => {
    if (!open) generation.current += 1;
  }, [open]);

  useEffect(
    () => () => {
      generation.current += 1;
      abandon();
    },
    [],
  );

  /** The sheet of a phrase that is on the screen now (a new vault, a reset). */
  const make = (phrase: string): boolean =>
    start('sheet', async (job) => {
      const { token } = await MemloreCore.makeRecoverySheet(phrase);
      return { type: 'sheet_made', job, token };
    });

  /** The same for typed words, which must be this vault's: `failed` with the reason. */
  const makeFromVault = (password: string, phrase: string): boolean =>
    start('sheet', async (job) => {
      const { token } = await MemloreCore.makeVaultRecoverySheet(password, phrase);
      return { type: 'sheet_made', job, token };
    });

  /**
   * Opens the picker and reads the 24 words of a recovery sheet; also while
   * locked and before there is a vault. Texts of its errors:
   * `transferErrorKey('read_sheet', error)`.
   */
  async function pick(): Promise<PickedPhrase> {
    if (pickingNow.current) return { error: null };
    pickingNow.current = true;
    setPicking(true);
    const gen = generation.current;
    try {
      const phrase = await MemloreCore.pickRecoverySheet();
      return gen === generation.current ? { phrase } : { error: null };
    } catch (e) {
      if (errorCode(e) === 'ERR_CANCELLED') return { error: null };
      const code = await failureCode(e);
      return { error: gen === generation.current ? code : null };
    } finally {
      pickingNow.current = false;
      setPicking(false);
    }
  }

  return { state, make, makeFromVault, preview, sharing, share, discard, picking, pick };
}
