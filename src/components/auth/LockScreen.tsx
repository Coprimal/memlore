import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useAuth } from '../../hooks/useAuth'
import { useForceRePairStore } from '../../hooks/useForceRePair'
import { useMoveWindowsHello } from '../../hooks/useMoveWindowsHello'
import { PasswordInput } from '../common/PasswordInput'
import { IconCustom } from '../common/IconCustom'
import { Button } from '../common/Button'
import { Callout } from '../common/Callout'
import { ForgotPasswordScreen } from './ForgotPasswordScreen'
import { AuthPageCard } from '../common/AuthPageCard'
import { WebSourceLink } from './WebSourceLink'
import { cn } from '../../lib/cn'
import {
  WEB_DEVICE_REMOVED,
  WEB_RECOVERY_LEASE,
  WEB_STORAGE_FULL,
  WEB_STORAGE_UNAVAILABLE,
  parseUnlockBlocked,
} from '../../lib/webUnlockErrors'
import { osTraits, unlockLabelKeys } from '../../lib/platform'
import { focusWebview } from '../../lib/tauri'

// The unlock waited for a re-pair, which may have changed the password. Mirrors the
// constant in `src-tauri/src/commands/crypto.rs`.
const INVALID_PASSWORD_AFTER_RE_PAIR = 'INVALID_PASSWORD_AFTER_RE_PAIR'

const UNLOCK_LABELS = unlockLabelKeys(osTraits.unlockKind)

/// LockScreen renders ONLY in password-locked mode. Device mode never
/// shows this screen — the key is loaded from the OS keychain at startup.
///
/// There is no "Create password" form here anymore. Fresh installs start in
/// device mode and land directly in the journal. To add a password, the user
/// goes to Settings → "Lock Journal".
export function LockScreen() {
  const { t } = useTranslation('auth')
  const { isBiometricAvailable, isBiometricEnabled, unlock, unlockWithBiometric } = useAuth()
  const { inOtherInstall } = useMoveWindowsHello()
  // "Re-pair this device" follows the unlock. The other reason only asks for a
  // reconnect, so it says nothing here.
  const rePairWaits = useForceRePairStore(
    (s) => s.forceRePairRequired && s.reason === 'vault_rotated',
  )
  const [password, setPassword] = useState('')
  const [error, setError] = useState('')
  // A refused password mounts the field again: it is disabled while it is checked,
  // and a disabled field loses the focus.
  const [refusals, setRefusals] = useState(0)
  const [isLoading, setIsLoading] = useState(false)
  const [isBiometricLoading, setIsBiometricLoading] = useState(false)
  const [showForgot, setShowForgot] = useState(false)

  const formRef = useRef<HTMLFormElement>(null)

  // `autoFocus` covers a start and a refused password. After a crash of the page
  // on Windows the field has the focus while the page itself gets no keys.
  useEffect(() => {
    const focusField = () => {
      const active = document.activeElement
      // Not away from a button somebody tabbed to.
      if (active && active !== document.body) return
      formRef.current?.querySelector('input')?.focus({ preventScroll: true })
    }
    focusField()
    if (osTraits.os === 'windows') {
      focusWebview().catch((err: unknown) => console.warn('focusWebview failed', err))
    }
    window.addEventListener('focus', focusField)
    return () => window.removeEventListener('focus', focusField)
  }, [])

  // In unlock mode we accept anything non-trivial and let the backend judge.
  const canSubmit = password.length >= 1 && !isLoading && !isBiometricLoading

  // Touch ID shows when the backend confirms availability and the user has
  // previously enabled biometric. Windows Hello set up in the other install
  // cannot unlock this one, and until that is known (`null`) it is not offered.
  const showBiometric = isBiometricAvailable && isBiometricEnabled && inOtherInstall === false

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault()
    setError('')
    setIsLoading(true)

    try {
      const result = await unlock(password)
      if (!result.success) {
        const blockedSeconds = parseUnlockBlocked(result.error)
        setError(
          blockedSeconds !== null
            ? t('lock.too_many_attempts', { seconds: blockedSeconds })
            : result.error === WEB_RECOVERY_LEASE
              ? t('lock.recovery_in_progress')
              : result.error === WEB_DEVICE_REMOVED
                ? t('web_removed.lock_error')
                : result.error === WEB_STORAGE_UNAVAILABLE
                  ? t('lock.storage_unavailable')
                  : result.error === WEB_STORAGE_FULL
                    ? t('lock.storage_full')
                    : result.error === INVALID_PASSWORD_AFTER_RE_PAIR
                      ? t('lock.invalid_password_after_re_pair')
                      : t('lock.invalid_password'),
        )
        setPassword('')
        setRefusals((n) => n + 1)
      }
    } finally {
      setIsLoading(false)
    }
  }

  const handleBiometricClick = async () => {
    setError('')
    setIsBiometricLoading(true)
    try {
      const result = await unlockWithBiometric()
      // The keyring's text also covers a locked keyring, which asks for nothing
      // and counts as cancelled.
      if (!result.success && (result.reason !== 'cancelled' || UNLOCK_LABELS.failed)) {
        setError(
          t(
            result.reason === 'turned_off'
              ? UNLOCK_LABELS.turnedOff
              : (UNLOCK_LABELS.failed ?? 'lock.biometric_failed'),
          ),
        )
      }
    } finally {
      setIsBiometricLoading(false)
    }
  }

  const buttonLabel = isLoading ? t('lock.unlocking') : t('lock.unlock')

  // The recovery-phrase reset flow takes over the whole screen. On success it
  // unlocks the app; on cancel it returns here.
  if (showForgot) {
    return <ForgotPasswordScreen onCancel={() => setShowForgot(false)} />
  }

  return (
    <AuthPageCard data-testid="lock-card" className="max-w-100 p-10">
      {/* Logo + headline */}
      <div className="mb-8 flex flex-col items-center gap-3 text-center">
        <img
          src={
            password.length > 0
              ? '/logo-without-container/logo-straight-close-eyes-256.png'
              : '/logo-without-container/logo-straight-256.png'
          }
          width={100}
          height={100}
          className="block shrink-0"
          alt=""
          aria-hidden="true"
          draggable={false}
        />
        <h1 className="font-title text-fg text-2xl font-extrabold">{t('lock.welcome_back')}</h1>
        <p className="text-fg-muted text-sm">{t('lock.encrypted_device')}</p>
      </div>

      {/* Form */}
      <form ref={formRef} onSubmit={handleSubmit} className="flex flex-col gap-4">
        <PasswordInput
          key={refusals}
          value={password}
          onChange={setPassword}
          placeholder={t('lock.password_placeholder')}
          disabled={isLoading || isBiometricLoading}
          autoFocus
          autoComplete="current-password"
        />

        {error && <Callout tone="danger">{error}</Callout>}

        <Button
          type="submit"
          variant="primary"
          size="lg"
          loading={isLoading}
          disabled={!canSubmit}
          className="mx-auto w-fit justify-center px-6"
        >
          {buttonLabel}
        </Button>

        {showBiometric && (
          <Button
            type="button"
            variant="secondary"
            size="lg"
            onClick={handleBiometricClick}
            loading={isBiometricLoading}
            disabled={isLoading || isBiometricLoading}
            icon={<IconCustom name="Biometric" size={16} />}
            className="mx-auto w-fit justify-center px-6"
          >
            {isBiometricLoading ? t(UNLOCK_LABELS.waiting) : t(UNLOCK_LABELS.button)}
          </Button>
        )}
      </form>

      {rePairWaits && (
        <p className="text-fg-muted mt-6 text-center text-xs leading-relaxed">
          {t('lock.re_pair_waits')}
        </p>
      )}

      {/* Footer — offline password reset via the 24-word recovery phrase.
            If this device has no stored recovery slot, the reset screen says so. */}
      <button
        type="button"
        onClick={() => {
          setError('')
          setShowForgot(true)
        }}
        disabled={isLoading || isBiometricLoading}
        className={cn(
          'text-fg-muted hover:text-fg mt-6 w-full text-center text-xs',
          'cursor-pointer transition-colors duration-(--motion-duration-base)',
          'disabled:cursor-not-allowed disabled:opacity-50',
        )}
      >
        {t('lock.forgot_password_link')}
      </button>
      <WebSourceLink />
    </AuthPageCard>
  )
}
