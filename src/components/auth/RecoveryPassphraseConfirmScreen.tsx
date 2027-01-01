import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Button } from '../common/Button'
import { Callout } from '../common/Callout'
import { PasswordInput } from '../common/PasswordInput'
import { AuthPageCard } from '../common/AuthPageCard'
import { cn } from '../../lib/cn'
import { osTraits, unlockLabelKeys } from '../../lib/platform'
import { recoveryPhraseWordLabelKey } from '../../lib/recoveryPhraseWordLabel'

// Starts the backend error when the words and the password were right but the OS
// unlock could not be set up. `OS_UNLOCK_SETUP_FAILED` in `commands/crypto.rs`.
const OS_UNLOCK_SETUP_FAILED = 'OS_UNLOCK_SETUP_FAILED'
const UNLOCK_LABELS = unlockLabelKeys(osTraits.unlockKind)

interface Props {
  challengeIndices: number[]
  error?: string
  /** `passwordOnly`: finish without the OS unlock picked earlier. */
  onSubmit: (answers: string[], password: string, passwordOnly: boolean) => Promise<void>
  onCancel: () => void
}

export function RecoveryPassphraseConfirmScreen({
  challengeIndices,
  error,
  onSubmit,
  onCancel,
}: Props) {
  const { t, i18n } = useTranslation('auth')
  const [answers, setAnswers] = useState<string[]>(() => challengeIndices.map(() => ''))
  const [password, setPassword] = useState('')
  const [isSubmitting, setIsSubmitting] = useState(false)

  const setAnswer = (index: number, value: string) => {
    setAnswers((prev) => {
      const next = [...prev]
      next[index] = value.toLowerCase().trim()
      return next
    })
  }

  const allFilled = answers.every((a) => a.length > 0) && password.length > 0
  const canSubmit = allFilled && !isSubmitting

  const osUnlockFailed = error?.startsWith(OS_UNLOCK_SETUP_FAILED) ?? false

  // I6: Map backend error string to a discriminated i18n key.
  // "incorrect password" → wrong_password; anything else → mismatch_error.
  const errorMsg = (() => {
    if (!error) return null
    if (osUnlockFailed) return t(UNLOCK_LABELS.setupFailed)
    const lower = error.toLowerCase()
    if (lower.includes('password') && !lower.includes('mnemonic')) {
      return t('recovery.wrong_password')
    }
    return t('recovery.mismatch_error')
  })()

  const wordPositionLabel = (position: number) => {
    const { key, ordinal } = recoveryPhraseWordLabelKey(position, i18n.language)
    return t(key, { ordinal })
  }

  const submit = async (passwordOnly: boolean) => {
    if (!canSubmit) return
    setIsSubmitting(true)
    try {
      await onSubmit(answers, password, passwordOnly)
    } catch (err) {
      // Error surfaces via the `error` prop from the hook — clear password
      // so the user must re-type it (security: don't leave it visible in the field).
      // Kept when only the OS unlock failed: it was right, and the next step needs it.
      if (!(err instanceof Error && err.message.startsWith(OS_UNLOCK_SETUP_FAILED))) {
        setPassword('')
      }
    } finally {
      setIsSubmitting(false)
    }
  }

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault()
    void submit(false)
  }

  return (
    <AuthPageCard data-testid="recovery-confirm-screen" className="max-w-120 p-8">
      {/* Header */}
      <div className="mb-6 flex flex-col gap-2">
        <h1 className="font-title text-fg text-2xl font-extrabold">
          {t('recovery.confirm_title')}
        </h1>
        <p className="text-fg-muted text-sm leading-relaxed">{t('recovery.confirm_body')}</p>
      </div>

      {/* Backend error — discriminated: OS unlock vs wrong password vs wrong mnemonic words */}
      {errorMsg && (
        <Callout tone={osUnlockFailed ? 'warning' : 'danger'} role="alert" className="mb-4">
          <p>{errorMsg}</p>
          {osUnlockFailed && (
            <Button
              variant="secondary"
              size="sm"
              className="mt-3"
              onClick={() => void submit(true)}
              disabled={!canSubmit}
            >
              {t('recovery.continue_password_only')}
            </Button>
          )}
        </Callout>
      )}

      <form onSubmit={handleSubmit} className="flex flex-col gap-5">
        {/* 4 word inputs */}
        <div className="flex flex-col gap-3">
          {challengeIndices.map((wordIndex, i) => (
            <div key={wordIndex} className="flex flex-col gap-1">
              <label htmlFor={`word-${i}`} className="text-fg-muted text-xs font-medium">
                {wordPositionLabel(wordIndex + 1)}
              </label>
              <input
                id={`word-${i}`}
                type="text"
                value={answers[i]}
                onChange={(e) => setAnswer(i, e.target.value)}
                onBlur={(e) => setAnswer(i, e.target.value)}
                disabled={isSubmitting}
                autoComplete="off"
                autoCorrect="off"
                autoCapitalize="none"
                spellCheck={false}
                className={cn(
                  'border-border-default bg-elevated text-fg rounded-xl border',
                  'px-3 py-2 font-mono text-sm',
                  'placeholder:text-fg-muted/50',
                  'focus:border-accent focus:outline-none',
                  'disabled:opacity-50',
                  'transition-colors duration-(--motion-duration-base)',
                )}
              />
            </div>
          ))}
        </div>

        {/* Password re-entry */}
        <div className="flex flex-col gap-1">
          <label htmlFor="confirm-password" className="text-fg-muted text-xs font-medium">
            {t('recovery.confirm_password_label')}
          </label>
          <PasswordInput
            id="confirm-password"
            value={password}
            onChange={setPassword}
            disabled={isSubmitting}
            autoComplete="current-password"
          />
        </div>

        {/* Action buttons */}
        <div className="flex flex-col gap-3 sm:flex-row sm:justify-end">
          <Button variant="ghost" size="md" onClick={onCancel} disabled={isSubmitting}>
            {t('recovery.cancel_setup')}
          </Button>
          <Button
            type="submit"
            variant="primary"
            size="md"
            loading={isSubmitting}
            disabled={!canSubmit}
          >
            {t('recovery.submit')}
          </Button>
        </div>
      </form>
    </AuthPageCard>
  )
}
