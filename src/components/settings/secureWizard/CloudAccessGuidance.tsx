import { useTranslation } from 'react-i18next'
import { useIcloudRoot } from '../../../hooks/useIcloudRoot'
import { cloudGuidanceVariant } from '../../../lib/cloudGuidanceVariant'
import { useSyncStore } from '../../../stores/syncStore'
import { Button } from '../../common/Button'
import { Tooltip } from '../../common/Tooltip'

const GOOGLE_STEP_KEYS = [
  'security.revoke.cloud_guidance_google_step1',
  'security.revoke.cloud_guidance_google_step2',
  'security.revoke.cloud_guidance_google_step3',
  'security.revoke.cloud_guidance_google_step4',
] as const

const ICLOUD_STEP_KEYS = [
  'security.revoke.cloud_guidance_icloud_step1',
  'security.revoke.cloud_guidance_icloud_step2',
] as const

interface CloudAccessGuidanceProps {
  provider?: string | null
}

export function CloudAccessGuidance({ provider: providerOverride }: CloudAccessGuidanceProps = {}) {
  const { t } = useTranslation('settings')
  const currentProvider = useSyncStore((state) => state.status?.provider ?? null)
  const provider = providerOverride === undefined ? currentProvider : providerOverride
  const variant = cloudGuidanceVariant(provider)

  if (variant === 'generic') {
    return (
      <div className="border-border-default rounded-2xl border p-4">
        <p className="text-fg-muted text-sm leading-relaxed">
          {t('security.revoke.cloud_guidance_generic')}
        </p>
      </div>
    )
  }

  const isGoogle = variant === 'google'
  const titleKey = isGoogle
    ? 'security.revoke.cloud_guidance_google_title'
    : 'security.revoke.cloud_guidance_icloud_title'
  const stepKeys = isGoogle ? GOOGLE_STEP_KEYS : ICLOUD_STEP_KEYS

  return (
    <div className="border-border-default flex flex-col gap-2 rounded-2xl border p-4">
      <p className="text-fg text-sm font-semibold">{t(titleKey)}</p>
      <ol className="text-fg-muted flex list-decimal flex-col gap-1.5 ps-5 text-sm leading-relaxed">
        {stepKeys.map((key) => (
          <li key={key} className="ps-1">
            {t(key)}
          </li>
        ))}
      </ol>
    </div>
  )
}

interface IcloudRootGuidanceProps {
  /** The folder was not found: also say how to get iCloud Drive. */
  missing: boolean
  /** The iCloud Drive folder in use; empty while unknown. */
  path: string
  /** A folder was stored: the caller probes iCloud again. */
  onChange: () => void
  disabled?: boolean
}

/**
 * Windows only: the iCloud Drive folder in use and the control to choose
 * another one. It shows even when the folder exists, so a wrong choice can be
 * corrected. A full-width row of the `CloudProviderPicker` grid.
 */
export function IcloudRootGuidance({
  missing,
  path,
  onChange,
  disabled = false,
}: IcloudRootGuidanceProps) {
  const { t } = useTranslation('settings')
  const { choosing, failed, chooseRoot } = useIcloudRoot()
  const pathKey = missing
    ? 'cloud.icloud_setup.folder_missing'
    : 'cloud.icloud_setup.folder_current'

  return (
    <div className="border-border-default col-span-full flex min-w-0 flex-col items-start gap-2 rounded-2xl border p-4 text-left">
      {missing && (
        <>
          <p className="text-fg text-sm font-semibold">{t('cloud.icloud_setup.title')}</p>
          <p className="text-fg-muted text-sm leading-relaxed">{t('cloud.icloud_setup.body')}</p>
        </>
      )}
      <div className="flex w-full min-w-0 items-center gap-3">
        <Button
          size="sm"
          loading={choosing}
          disabled={disabled}
          onClick={() => {
            void chooseRoot().then((stored) => {
              if (stored) onChange()
            })
          }}
          className="shrink-0"
          data-testid="icloud-choose-root"
        >
          {t('cloud.icloud_setup.choose_folder')}
        </Button>
        {path && (
          <Tooltip content={path} placement="top" className="min-w-0">
            <span className="text-fg-muted truncate text-xs">{t(pathKey, { path })}</span>
          </Tooltip>
        )}
      </div>
      {failed && (
        <p role="alert" className="text-danger-text text-xs">
          {t('cloud.icloud_setup.refused')}
        </p>
      )}
    </div>
  )
}
