import { openUrl } from '@tauri-apps/plugin-opener'
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useForceRePairStore } from '../../hooks/useForceRePair'
import { useIcloudAvailability } from '../../hooks/useIcloudAvailability'
import { usePickFolder } from '../../hooks/usePickFolder'
import { errMsg } from '../../lib/errMsg'
import { capabilities, isWeb } from '../../lib/platform'
import { pickerIcloudAvailable, providerLabel } from '../../lib/providerLabel'
import { INVALID_PASSWORD_KEY } from '../../lib/rotationErrorKey'
import {
  cloudFolderConnect,
  gdriveBeginConnect,
  gdriveCompleteConnect,
  gdriveDisconnect,
  gdriveGetStatus,
  recheckForceRePair,
  verifyPassword,
  type CloudProviderKind,
  type GdriveConnectOutcome,
} from '../../lib/tauri'
import { errorKeyForMessage } from '../../stores/gdriveConnectStore'
import { useSyncStore } from '../../stores/syncStore'
import { Button } from '../common/Button'
import { Callout } from '../common/Callout'
import { PasswordInput } from '../common/PasswordInput'
import { CloudProviderPicker } from '../settings/CloudProviderPicker'

interface Props {
  /** Where the vault syncs; null when the sync settings are gone. */
  provider: CloudProviderKind | null
  /**
   * Optional contextual note above the password field. Omit when the host
   * screen already shows a description (e.g. `ReconnectDriveScreen`).
   */
  hint?: string
  /** The reconnect verified the vault and the backend cleared the flag. */
  onResolved: () => void
  /**
   * Shown when the reconnect succeeded but the flag still stands. On a host with
   * no phrase form this is near-unreachable: a `vault_rotated` outcome re-routes
   * to `ForceRePairScreen` via the store before it can paint. It still fires for
   * a flag that survives an otherwise-healthy reconnect.
   */
  stillRequiredMessage: string
  /** Shows `stillRequiredMessage` in place of this form, for a host that closes it. */
  onStillRequired?: () => void
  /** Blocks the form while the caller runs a conflicting flow (e.g. re-pair). */
  disabled?: boolean
  /**
   * Collapses a hosting hatch. Rendered as a Cancel button that this component
   * disables mid-OAuth — the host gates its own conflicting flow on the hatch
   * staying open, so letting the user collapse it mid-flight would unblock a
   * re-pair that must not run concurrently with the connect.
   */
  onCancel?: () => void
}

/**
 * Cloud reconnect flow, shared by `ReconnectDriveScreen` (where it is the
 * whole screen) and `ForceRePairScreen` (where it is a collapsed escape hatch).
 *
 * Both the vault check and the mnemonic re-pair need a live Drive session, so a
 * device with an expired refresh token has no route out of either screen without
 * this. The same for a folder vault whose folder moved, or whose sync settings
 * are gone: any provider but Google Drive shows the picker of the sync settings.
 * The connect verifies the current local password in password mode, so the form
 * collects it.
 *
 * Self-escalating: when the reconnect reveals a genuine peer rotation, the
 * backend returns `needs_force_re_pair` and this pushes the reason into
 * `useForceRePairStore` — which re-routes `App` to `ForceRePairScreen`. That is
 * what lets `ReconnectDriveScreen` omit the recovery phrase field without ever
 * dead-ending a user whose vault really did move.
 */
export function DriveReconnectForm({
  provider,
  hint,
  onResolved,
  stillRequiredMessage,
  onStillRequired,
  disabled = false,
  onCancel,
}: Props) {
  const { t } = useTranslation(['auth', 'settings'])
  const [password, setPassword] = useState('')
  const [isReconnecting, setIsReconnecting] = useState(false)
  const [error, setError] = useState('')
  const [info, setInfo] = useState('')
  const { t: tSettings } = useTranslation('settings')
  const icloud = useIcloudAvailability()
  const pickFolder = usePickFolder()
  const [picked, setPicked] = useState<CloudProviderKind | null>(null)
  const [localPath, setLocalPath] = useState<string | null>(null)
  const target = picked ?? provider
  const showPicker = provider !== 'gdrive'

  // The folder in use, so that one that is only back again needs no new choice.
  useEffect(() => {
    void gdriveGetStatus()
      .then((status) => {
        if (status.provider === 'local') setLocalPath((path) => path ?? status.rootPath ?? null)
      })
      .catch(() => {})
  }, [])

  const canSubmit = password.length > 0 && target !== null && !isReconnecting && !disabled

  const stillRequired = () => (onStillRequired ?? (() => setInfo(stillRequiredMessage)))()

  /** Connects `to`, or returns null when this device is connected there already. */
  const connect = async (to: CloudProviderKind): Promise<GdriveConnectOutcome | null> => {
    if (to === 'gdrive') {
      // Connected elsewhere. Not on the web, whose popup needs the click gesture.
      if (!isWeb && provider !== 'gdrive') await gdriveDisconnect()
      const begin = await gdriveBeginConnect()
      // Web: begin already opened the sign-in popup inside the click gesture.
      if (!isWeb) await openUrl(begin.authUrl)
      return gdriveCompleteConnect(begin.sessionId, password)
    }
    const status = await gdriveGetStatus()
    if (status.connected) {
      if (to === status.provider && (to === 'icloud' || localPath === status.rootPath)) return null
      // A folder connect is refused while anything is connected.
      await gdriveDisconnect()
    }
    return cloudFolderConnect(crypto.randomUUID(), to, to === 'local' ? localPath : null, password)
  }

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault()
    if (!canSubmit) return
    setError('')
    setInfo('')
    if (target === 'local' && !localPath) {
      setError(t('settings:cloud.errors.folder_required'))
      return
    }
    setIsReconnecting(true)
    try {
      // Before the browser opens, and before anything is disconnected.
      if (!isWeb && !(await verifyPassword(password))) {
        setError(t(INVALID_PASSWORD_KEY))
        return
      }
      const outcome = await connect(target)
      if (outcome?.outcome === 'needs_force_re_pair') {
        // Token persisted, vault genuinely rotated — re-pair is now possible.
        // Routes to ForceRePairScreen when the caller had no phrase form.
        useForceRePairStore.getState().setForceRePair(outcome.reason)
        stillRequired()
        return
      }
      if (outcome && outcome.outcome !== 'ready') {
        // Cloud vault is in a state this screen cannot recover from (mode
        // mismatch, V1 wipe). Surface it rather than pretend.
        setError(t('force_re_pair.reconnect.unexpected_outcome', { outcome: outcome.outcome }))
        return
      }
      // Connected and the fingerprint check passed inside the connect flow —
      // but the connect flow never clears the flag itself (see gdrive.rs), so
      // run the recheck to clear a stale flag and dismiss.
      const cleared = await recheckForceRePair()
      if (cleared) {
        onResolved()
      } else {
        stillRequired()
      }
    } catch (err) {
      // The backend's own text goes to the console.
      console.error('Cloud reconnect failed:', err)
      setError(t(errorKeyForMessage(errMsg(err)), { provider: providerLabel(target, tSettings) }))
    } finally {
      // What the host says about the provider comes from there.
      void useSyncStore.getState().refresh()
      // Clear the plaintext password on every exit path (success AND error) —
      // it is a secret; do not let it linger in component state for a retry.
      setPassword('')
      setIsReconnecting(false)
    }
  }

  return (
    <form onSubmit={handleSubmit} className="flex flex-col gap-3">
      {hint && <p className="text-fg-muted text-xs leading-relaxed">{hint}</p>}
      {showPicker && (
        <CloudProviderPicker
          value={target}
          onChange={setPicked}
          localPath={localPath}
          onPickFolder={() => {
            void pickFolder().then((path) => {
              if (!path) return
              setPicked('local')
              setLocalPath(path)
              setError('')
            })
          }}
          icloudAvailable={pickerIcloudAvailable(
            capabilities.icloud,
            icloud.available,
            icloud.loading,
          )}
          icloudPath={icloud.path}
          onIcloudRootChange={icloud.refresh}
          disabled={isReconnecting || disabled}
        />
      )}
      <PasswordInput
        value={password}
        onChange={setPassword}
        placeholder={t('force_re_pair.reconnect.password_placeholder')}
        autoComplete="current-password"
        disabled={isReconnecting || disabled}
      />

      {info && <Callout tone="warning">{info}</Callout>}

      {error && <Callout tone="danger">{error}</Callout>}

      <div className="mt-4 flex items-center justify-center gap-2">
        {onCancel && (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            // Never let the user collapse the hatch mid-OAuth: the host gates
            // its own re-pair on this staying open, and the in-flight connect
            // cannot be aborted — only hidden.
            disabled={isReconnecting}
            onClick={onCancel}
          >
            {t('force_re_pair.reconnect.cancel')}
          </Button>
        )}
        <Button
          className="w-fit px-6"
          type="submit"
          variant="primary"
          loading={isReconnecting}
          disabled={!canSubmit}
        >
          {isReconnecting
            ? t('force_re_pair.reconnect.submitting')
            : t('force_re_pair.reconnect.submit')}
        </Button>
      </div>
    </form>
  )
}
