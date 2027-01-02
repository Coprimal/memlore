import { openUrl } from '@tauri-apps/plugin-opener'
import { CheckCircle } from 'lucide-react'
import { useId, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useForceRePairStore } from '../../../../hooks/useForceRePair'
import { useWizardRevoke, type WizardRevokeArgs } from '../../../../hooks/useWizardRevoke'
import { cloudGuidanceVariant } from '../../../../lib/cloudGuidanceVariant'
import { asCloudProviderKind, providerLabel } from '../../../../lib/providerLabel'
import { INVALID_PASSWORD_KEY, needsResumeDialog } from '../../../../lib/rotationErrorKey'
import { gdriveDisconnect, gdriveGetStatus, verifyPassword } from '../../../../lib/tauri'
import {
  useGdriveConnectStore,
  type GdriveConnectTarget,
} from '../../../../stores/gdriveConnectStore'
import { scrollToAlert } from '../../../../lib/scrollToAlert'
import { useSecureWizardStore } from '../../../../stores/secureWizardStore'
import { useSyncStore } from '../../../../stores/syncStore'
import { useTabStore } from '../../../../stores/tabStore'
import { useUiStore } from '../../../../stores/uiStore'
import { Button } from '../../../common/Button'
import { Callout } from '../../../common/Callout'
import { PasswordInput } from '../../../common/PasswordInput'
import { CloudAccessGuidance } from '../CloudAccessGuidance'
import { closeUnfinishedRevoke } from '../closeUnfinishedRevoke'
import {
  RevokeCredentialFields,
  type RevokeCredentialValues,
} from '../fields/RevokeCredentialFields'
import type { SecureWizardStepProps } from '../types'
import { WizardDiagram } from '../WizardDiagram'

const GOOGLE_PERMISSIONS_URL = 'https://myaccount.google.com/permissions'
const GENERIC_ERROR_KEY = 'settings:security.secure_wizard.errors.generic'
const GENERIC_CONNECT_ERROR_KEY = 'auth:onboarding.drive.error_generic'

type DisconnectStatus = 'idle' | 'running' | 'done' | 'error'

const EMPTY_REVOKE_CREDENTIALS: RevokeCredentialValues = {
  phrase: '',
  password: '',
  confirmText: '',
  isValid: false,
}

interface CutoffRevokeStepProps extends SecureWizardStepProps {
  deviceId: string
  run: (args: WizardRevokeArgs) => Promise<string | null | undefined>
}

function CutoffRevokeStep({ deviceId, run, render }: CutoffRevokeStepProps) {
  const { t } = useTranslation()
  const errorKey = useSecureWizardStore((store) => store.errorKey)
  const running = useSecureWizardStore((store) => store.stepStatus === 'running')
  const choose = useSecureWizardStore((store) => store.choose)
  const setStepStatus = useSecureWizardStore((store) => store.setStepStatus)
  const [credentials, setCredentials] = useState<RevokeCredentialValues>(EMPTY_REVOKE_CREDENTIALS)
  const [fieldsKey, setFieldsKey] = useState(0)

  const handleRevoke = async () => {
    if (!credentials.isValid || useUiStore.getState().rotationBusy) return
    const args = {
      deviceId,
      password: credentials.password,
      phrase: credentials.phrase,
    }
    // The fields start again with the phrase and the typed word, without the
    // password: a wrong one is the only thing to type again.
    setCredentials({ ...credentials, password: '', isValid: false })
    setFieldsKey((key) => key + 1)
    const result = run(args)
    setStepStatus('running')

    // Read from the run: an app lock can unmount this component meanwhile.
    const failure = await result
    if (failure === null) {
      setStepStatus('done')
      choose('next')
      return
    }
    if (failure === undefined) {
      // Another run owns the rotation, so this one never started.
      setStepStatus('idle')
      return
    }
    if (needsResumeDialog(failure)) setCredentials(EMPTY_REVOKE_CREDENTIALS)
    // Mounted again, so that the password field can take the focus.
    setFieldsKey((key) => key + 1)
    setStepStatus('error', failure)
  }

  if (errorKey && needsResumeDialog(errorKey)) {
    return render({
      content: <Callout tone="danger">{t(errorKey)}</Callout>,
      primaryAction: {
        label: t('settings:security.secure_wizard.close'),
        onClick: closeUnfinishedRevoke,
      },
    })
  }

  return render({
    description: t('settings:security.secure_wizard.cutoff.step1_body'),
    content: (
      <div className="flex flex-col gap-4">
        <Callout tone="warning">{t('settings:security.revoke.warning_repair')}</Callout>
        <RevokeCredentialFields
          key={fieldsKey}
          onChange={setCredentials}
          initial={credentials}
          focusPassword={errorKey === INVALID_PASSWORD_KEY}
          disabled={running}
        />
        {errorKey && (
          <p ref={scrollToAlert} role="alert" className="text-danger-text text-sm leading-relaxed">
            {t(errorKey)}
          </p>
        )}
      </div>
    ),
    primaryAction: {
      label: running
        ? t('settings:security.secure_wizard.revoke.running')
        : t('settings:security.revoke.revoke'),
      onClick: () => void handleRevoke(),
      variant: 'destructive',
      disabled: !credentials.isValid,
      loading: running,
    },
  })
}

interface CutoffReconnectStepProps extends SecureWizardStepProps {
  /** Where the vault synced before step 2; null when that is not known. */
  target: GdriveConnectTarget | null
}

function CutoffReconnectStep({ target, render }: CutoffReconnectStepProps) {
  const { t } = useTranslation()
  const { t: tSettings } = useTranslation('settings')
  const choose = useSecureWizardStore((store) => store.choose)
  const close = useSecureWizardStore((store) => store.close)
  const setStepStatus = useSecureWizardStore((store) => store.setStepStatus)
  const connectStatus = useGdriveConnectStore((store) => store.status)
  const connectPhase = useGdriveConnectStore((store) => store.phase)
  const storeErrorKey = useGdriveConnectStore((store) => store.errorKey)
  const i18nProvider = { provider: providerLabel(target?.provider ?? 'gdrive', tSettings) }
  const [password, setPassword] = useState('')
  const [checking, setChecking] = useState(false)
  const [checkErrorKey, setCheckErrorKey] = useState<string | null>(null)
  const connectErrorKey = checkErrorKey ?? storeErrorKey
  const passwordId = useId()
  const connecting = checking || connectStatus === 'connecting'

  // Google's sign-in opens in the browser before the connect itself checks the
  // password, so a wrong one is caught here. A folder connect checks it first.
  const findProblem = async (candidate: string): Promise<string | null> => {
    if (target?.provider !== 'gdrive') return null
    setChecking(true)
    try {
      return (await verifyPassword(candidate)) ? null : INVALID_PASSWORD_KEY
    } catch {
      return GENERIC_ERROR_KEY
    } finally {
      setChecking(false)
    }
  }

  const handleConnect = async () => {
    if (password.length < 1 || connecting) return

    const currentPassword = password
    setPassword('')
    setCheckErrorKey(null)
    setStepStatus('running')
    const problem = await findProblem(currentPassword)
    if (!target || problem) {
      const key = problem ?? GENERIC_CONNECT_ERROR_KEY
      setCheckErrorKey(key)
      setStepStatus('error', key)
      return
    }
    await useGdriveConnectStore.getState().connect(currentPassword, target)

    const result = useGdriveConnectStore.getState()
    if (result.status === 'success') {
      result.acknowledgeResult()
      setStepStatus('done')
      choose('next')
      return
    }

    if (useForceRePairStore.getState().forceRePairRequired) {
      setStepStatus('idle')
      close()
      return
    }

    if (result.status === 'error') {
      setStepStatus('error', result.errorKey ?? GENERIC_ERROR_KEY)
      return
    }

    setStepStatus('idle')
  }

  const handleSkip = () => {
    setPassword('')
    choose('next')
  }

  const openSyncSettings = () => {
    setPassword('')
    useTabStore.getState().updateActiveTab({ settingsCategory: 'sync' })
    close()
  }

  const phaseKey = connectPhase ? (`auth:onboarding.drive.progress.${connectPhase}` as const) : null

  return render({
    description: t('settings:security.secure_wizard.cutoff.step3_body'),
    content: (
      <div className="flex flex-col gap-4">
        <div className="flex justify-center">
          <WizardDiagram
            variant="cloud-cut"
            ariaLabel={t('settings:security.secure_wizard.diagrams.cloud_cut')}
          />
        </div>
        <div className="flex flex-col gap-1">
          <label htmlFor={passwordId} className="text-fg-muted text-xs font-medium">
            {t('settings:security.secure_wizard.cutoff.password_label')}
          </label>
          <PasswordInput
            id={passwordId}
            value={password}
            onChange={setPassword}
            placeholder={t('settings:security.secure_wizard.cutoff.password_placeholder')}
            disabled={connecting}
            autoFocus
            autoComplete="current-password"
          />
        </div>
        {phaseKey && (
          <p aria-live="polite" className="text-fg-muted text-sm">
            {t(phaseKey)}
          </p>
        )}
        {connectErrorKey && (
          <div className="flex flex-col gap-3">
            <p role="alert" className="text-danger-text text-sm leading-relaxed">
              {t(connectErrorKey, i18nProvider)}
            </p>
            {connectErrorKey === GENERIC_CONNECT_ERROR_KEY && (
              <Button variant="secondary" size="sm" onClick={openSyncSettings}>
                {t('settings:security.secure_wizard.cutoff.step3_open_sync_settings')}
              </Button>
            )}
          </div>
        )}
        {!connecting && (
          <Button variant="ghost" size="sm" onClick={handleSkip} className="self-start">
            {t('settings:security.secure_wizard.cutoff.skip')}
          </Button>
        )}
      </div>
    ),
    primaryAction: {
      label: connecting
        ? t('settings:security.secure_wizard.cutoff.connecting')
        : t('settings:security.secure_wizard.cutoff.connect'),
      onClick: () => void handleConnect(),
      disabled: password.length < 1,
      loading: connecting,
    },
  })
}

export function CutoffSteps({ render }: SecureWizardStepProps) {
  const { t } = useTranslation()
  const state = useSecureWizardStore((store) => store.state)
  const choose = useSecureWizardStore((store) => store.choose)
  const close = useSecureWizardStore((store) => store.close)
  const setStepStatus = useSecureWizardStore((store) => store.setStepStatus)
  const rotationBusy = useUiStore((store) => store.rotationBusy)
  const { run: runRevoke } = useWizardRevoke()
  const [disconnectStatus, setDisconnectStatus] = useState<DisconnectStatus>('idle')
  const [accessEnded, setAccessEnded] = useState(false)
  const [googleOpenFailed, setGoogleOpenFailed] = useState(false)
  const [guidanceProvider] = useState(() => useSyncStore.getState().status?.provider ?? null)
  const [reconnectTarget, setReconnectTarget] = useState<GdriveConnectTarget | null>(null)

  const handleDisconnect = async () => {
    if (disconnectStatus === 'running') return
    setDisconnectStatus('running')
    setStepStatus('running')
    try {
      // The disconnect forgets the provider and the folder; step 3 needs both.
      const { connected, provider, rootPath } = await gdriveGetStatus()
      if (connected) {
        const kind = asCloudProviderKind(provider) ?? 'gdrive'
        setReconnectTarget({
          provider: kind,
          rootPath: kind === 'local' ? rootPath : undefined,
        })
      }
      await gdriveDisconnect()
      await useSyncStore.getState().refresh()
      setDisconnectStatus('done')
      setStepStatus('done')
    } catch {
      setDisconnectStatus('error')
      setStepStatus('error', GENERIC_ERROR_KEY)
    }
  }

  const handleOpenGoogle = async () => {
    setGoogleOpenFailed(false)
    try {
      await openUrl(GOOGLE_PERMISSIONS_URL)
    } catch {
      setGoogleOpenFailed(true)
    }
  }

  // Step 2 is only reached after a revoke that succeeded.
  const canContinueFromStep2 = disconnectStatus === 'done' && accessEnded && !rotationBusy

  switch (state.step) {
    case 'cutoff_1':
      if (!state.targetDevice) {
        return render({
          content: (
            <p role="alert" className="text-danger-text text-sm leading-relaxed">
              {t(GENERIC_ERROR_KEY)}
            </p>
          ),
          primaryAction: null,
        })
      }
      return <CutoffRevokeStep deviceId={state.targetDevice.id} run={runRevoke} render={render} />

    case 'cutoff_2':
      return render({
        description: t('settings:security.secure_wizard.cutoff.step2_body'),
        content: (
          <div className="flex flex-col gap-4">
            <div className="flex justify-center">
              <WizardDiagram
                variant="cloud-cut"
                ariaLabel={t('settings:security.secure_wizard.diagrams.cloud_cut')}
              />
            </div>

            <Callout tone="warning">
              <p className="leading-relaxed">
                {t('settings:security.secure_wizard.cutoff.step2_not_sufficient')}
              </p>
              <p className="mt-2 leading-relaxed">
                {t('settings:security.secure_wizard.cutoff.step2_no_delete_reassurance')}
              </p>
            </Callout>

            <Button
              variant="secondary"
              size="sm"
              onClick={() => void handleDisconnect()}
              loading={disconnectStatus === 'running'}
              disabled={disconnectStatus === 'done' || disconnectStatus === 'running'}
              icon={
                disconnectStatus === 'done' ? (
                  <CheckCircle className="text-success size-4" strokeWidth={1.75} />
                ) : undefined
              }
              className="self-start"
            >
              {t(
                disconnectStatus === 'done'
                  ? 'settings:security.secure_wizard.cutoff.disconnect_done'
                  : 'settings:security.secure_wizard.cutoff.disconnect_button',
              )}
            </Button>
            {disconnectStatus === 'error' && (
              <p role="alert" className="text-danger-text text-sm">
                {t(GENERIC_ERROR_KEY)}
              </p>
            )}

            {cloudGuidanceVariant(guidanceProvider) === 'google' && (
              <Button
                variant="secondary"
                size="sm"
                onClick={() => void handleOpenGoogle()}
                className="self-start"
              >
                {t('settings:security.secure_wizard.cutoff.open_google_button')}
              </Button>
            )}
            {googleOpenFailed && (
              <p role="alert" className="text-danger-text text-sm">
                {t(GENERIC_ERROR_KEY)}
              </p>
            )}
            <CloudAccessGuidance provider={guidanceProvider} />

            <label className="text-fg flex items-start gap-2 text-sm">
              <input
                type="checkbox"
                checked={accessEnded}
                onChange={(event) => setAccessEnded(event.target.checked)}
                className="border-border-default accent-accent mt-0.5 size-4 rounded"
              />
              <span>{t('settings:security.secure_wizard.cutoff.step2_confirm_gate')}</span>
            </label>
          </div>
        ),
        primaryAction: {
          label: t('settings:security.secure_wizard.cutoff.step3_title'),
          onClick: () => choose('next'),
          disabled: !canContinueFromStep2,
        },
      })

    case 'cutoff_3':
      return <CutoffReconnectStep target={reconnectTarget} render={render} />

    case 'cutoff_done':
      return render({
        description: t('settings:security.secure_wizard.cutoff.done_body'),
        content: (
          <div className="flex flex-col gap-4">
            <div className="flex justify-center">
              <WizardDiagram
                variant="cloud-cut"
                ariaLabel={t('settings:security.secure_wizard.diagrams.cloud_cut')}
              />
            </div>
            {state.needsPhraseReset && (
              <Button variant="secondary" size="sm" className="self-start" onClick={close}>
                {t('settings:security.secure_wizard.close')}
              </Button>
            )}
          </div>
        ),
        primaryAction: state.needsPhraseReset
          ? {
              label: t('settings:security.secure_wizard.chain.next_words_reset'),
              onClick: () => choose('next'),
            }
          : {
              label: t('settings:security.secure_wizard.done'),
              onClick: close,
            },
      })

    default:
      return null
  }
}
