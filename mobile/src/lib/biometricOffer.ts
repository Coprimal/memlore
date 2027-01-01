import { Alert } from 'react-native';

import { errorMessage } from '@/src/components/ErrorText';
import { biometricName } from '@/src/components/SecurityPanel';
import type { Vault } from '@/src/hooks/useVault';
import { t } from '@/src/i18n';

// The alert is up: a second call must not stack another one.
let asking = false;

/**
 * Offers to turn Face ID/Touch ID on again after a new password turned it off
 * (`vault.offerBiometric`), once: every answer ends the offer. Call it when no sheet is up or
 * leaving, or iOS can lose the alert.
 */
export function offerBiometricAgain(vault: Vault): void {
  if (!vault.offerBiometric || asking) return;
  asking = true;
  const kind = biometricName(vault.biometric.kind);
  Alert.alert(
    t('mobile.account.biometric_off_title', { kind }),
    t('mobile.account.biometric_off_body', { kind }),
    [
      {
        text: t('mobile.account.biometric_off_later'),
        style: 'cancel',
        onPress: () => {
          asking = false;
          vault.dismissBiometricOffer();
        },
      },
      {
        text: t('mobile.account.biometric_off_confirm'),
        onPress: () => {
          // Never rejects. A cancelled prompt or a failure leaves it off, for Settings to turn on.
          void vault.enableBiometric().then((result) => {
            asking = false;
            vault.dismissBiometricOffer();
            // No error after a cancel or a lock. Only Settings would show it otherwise.
            if (!result.ok && result.error !== null) {
              Alert.alert(
                t('mobile.unlock_with_biometric', { kind }),
                errorMessage(result.error) ?? undefined,
              );
            }
          });
        },
      },
    ],
  );
}
