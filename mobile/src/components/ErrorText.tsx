import { NoticeBox } from '@/src/components/ui/NoticeBox';
import type { VaultError } from '@/src/hooks/useVault';
import { t } from '@/src/i18n';

/** The translated message for a vault error, or null when there is none. */
export function errorMessage(error: VaultError | null): string | null {
  if (error === 'wrong_password') return t('lock.invalid_password');
  if (error === 'biometric_disabled') return t('mobile.biometric_disabled');
  // Every other key reads as the general failure until it has its own text.
  return error === null ? null : t('mobile.error');
}

export function ErrorText({ message }: { message: string | null }) {
  if (!message) return null;
  return <NoticeBox testID="vault-error" tone="danger" text={message} />;
}
