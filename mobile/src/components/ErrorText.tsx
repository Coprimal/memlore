import { NoticeBox } from '@/src/components/ui/NoticeBox';
import type { VaultError } from '@/src/hooks/useVault';
import { t } from '@/src/i18n';

/** The translated message for a vault error, or null when there is none. */
export function errorMessage(error: VaultError | null): string | null {
  if (error === 'wrong_password') return t('lock.invalid_password');
  if (error === 'biometric_disabled') return t('mobile.biometric_disabled');
  if (error === 'wrong_phrase') return t('forgot.error_fallback');
  if (error === 'no_recovery_slot') return t('mobile.account.no_slot');
  if (error === 'boot_file_unrepairable') return t('forgot.boot_file_unrecoverable');
  if (error === 'sync_busy') return t('mobile.account.sync_busy');
  if (error === 'rotation_pending') return t('mobile.account.rotation_pending');
  // `failed`, `invalid_input` (the form checks its fields first) and any key
  // without a text of its own.
  return error === null ? null : t('mobile.error');
}

/** `attempt`: see `NoticeBox`. */
export function ErrorText({ message, attempt }: { message: string | null; attempt?: number }) {
  if (!message) return null;
  return <NoticeBox testID="vault-error" tone="danger" text={message} announce attempt={attempt} />;
}
