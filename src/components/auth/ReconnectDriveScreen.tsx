import { RefreshCw } from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { useStaleForceRePairRecheck } from '../../hooks/useStaleForceRePairRecheck'
import { cn } from '../../lib/cn'
import { asCloudProviderKind, providerLabel } from '../../lib/providerLabel'
import { useSyncStore } from '../../stores/syncStore'
import { AuthPageCard } from '../common/AuthPageCard'
import { DriveReconnectForm } from './DriveReconnectForm'
import { WebSourceLink } from './WebSourceLink'

interface Props {
  onCompleted: () => void
}

/**
 * Shown when the backend could not VERIFY the cloud keyring (reason
 * `keyring_check_inconclusive`, or an unknown reason) — as opposed to detecting
 * a real peer rotation.
 *
 * Reconnecting the cloud is the only action needed here, so this screen
 * deliberately has no recovery phrase field: the flag came from a failed check
 * (dead token, network blip, or a cloud keyring that no longer exists), none of
 * which the 24 words can fix. Offering them would be worse than useless — when
 * the cloud keyring is gone the mnemonic path fails with "vault may be
 * corrupted", which reads like data loss and is how users conclude their
 * journal is gone.
 *
 * Nothing is lost by omitting the field: if the reconnect turns up a genuine
 * rotation, `DriveReconnectForm` pushes `vault_rotated` into the store and
 * `App` re-routes to `ForceRePairScreen`, which does ask for the phrase.
 */
export function ReconnectDriveScreen({ onCompleted }: Props) {
  const { t } = useTranslation('auth')
  const { t: tSettings } = useTranslation('settings')
  // Null when the sync settings of this device are gone.
  const provider = useSyncStore((s) => asCloudProviderKind(s.status?.provider))
  const i18nProvider = {
    provider: provider
      ? providerLabel(provider, tSettings)
      : t('force_re_pair.reconnect.your_cloud'),
  }

  useStaleForceRePairRecheck(onCompleted)

  return (
    <AuthPageCard className={cn('p-8', provider === 'gdrive' ? 'max-w-110' : 'max-w-180')}>
      <div className="mb-6 flex flex-col items-center gap-3 text-center">
        <div className="bg-accent/10 flex items-center justify-center rounded-full p-3">
          <RefreshCw className="text-accent size-6" strokeWidth={1.75} />
        </div>
        <h1 className="font-title text-fg text-2xl font-extrabold">
          {t('reconnect_drive.title', i18nProvider)}
        </h1>
        <p className="text-fg-muted text-sm leading-relaxed">
          {t(provider === 'gdrive' ? 'reconnect_drive.body' : 'reconnect_drive.body_folder')}
        </p>
      </div>

      <DriveReconnectForm
        provider={provider}
        onResolved={onCompleted}
        stillRequiredMessage={t('reconnect_drive.still_required')}
      />
      <WebSourceLink />
    </AuthPageCard>
  )
}
