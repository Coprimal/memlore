import { useMemo, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Modal } from '../common/Modal'
import { Button } from '../common/Button'
import { Callout } from '../common/Callout'
import { PasswordInput } from '../common/PasswordInput'
import { TextInput } from '../common/TextInput'
import { refreshBiometricEnabled } from '../../hooks/useAuth'
import { BIP39_EN } from '../../lib/bip39-wordlist-en'
import { errMsg } from '../../lib/errMsg'
import { RESUME_WORDS_REQUIRED_KEY, resumeErrorKey } from '../../lib/rotationErrorKey'
import { resumeRotation } from '../../lib/tauri'

interface Props {
  open: boolean
  /**
   * True when the interrupted job is a REVOKE rotation (requires 24-word
   * recovery phrase). False for plain ROTATE jobs (password only). Null when
   * the kind is not known: the phrase is then optional until the backend asks.
   */
  isRevoke: boolean | null
  onCompleted: () => void
}

/**
 * Modal shown on startup when a crash-interrupted rotation is detected, and
 * after a revoke that failed and may be half done (then there can be no job).
 *
 * - ROTATE job: user supplies only their current device password.
 * - REVOKE job: user must also supply the 24-word recovery phrase.
 * - Kind not known: the phrase field is there, and required only once the
 *   backend says that the job needs it.
 *
 * This corresponds to the `xj://rotation-resume-required` backend event,
 * handled by `useRotationResume`.
 */
export function RotationResumeModal({ open, isRevoke, onCompleted }: Props) {
  const { t } = useTranslation('settings')
  const [password, setPassword] = useState('')
  const [phrase, setPhrase] = useState('')
  const [phraseRequired, setPhraseRequired] = useState(false)
  const [isBusy, setIsBusy] = useState(false)
  const [error, setError] = useState('')

  const words = useMemo(() => phrase.trim().split(/\s+/).filter(Boolean), [phrase])
  const wordCount = words.length
  const unknownWords = useMemo(() => words.filter((w) => !BIP39_EN.has(w.toLowerCase())), [words])
  const passphraseReady = wordCount === 24 && unknownWords.length === 0

  // ROTATE: only password required. REVOKE: password + valid 24-word phrase.
  // Not known: a phrase that was started must be complete.
  const phraseOk =
    isRevoke === false || passphraseReady || (isRevoke === null && !phraseRequired && !wordCount)
  const canResume = password.length > 0 && phraseOk && !isBusy

  const handleResume = async () => {
    if (!canResume) return
    setError('')
    setIsBusy(true)
    try {
      // For ROTATE jobs the backend resumes from the stash — no phrase needed.
      // For REVOKE jobs the mnemonic is required to reconstruct the device key.
      await resumeRotation(
        password,
        isRevoke !== false && wordCount > 0 ? phrase.trim().toLowerCase() : undefined,
      )
      // The dialog stays mounted and can open again in the same session: it must
      // not keep the password, the words or its busy state.
      setPassword('')
      setPhrase('')
      setPhraseRequired(false)
      setIsBusy(false)
      onCompleted()
    } catch (err) {
      // Tauri v2 rejects `Result<_, String>` commands with a plain string, not
      // an Error — so `err instanceof Error` is false for every backend failure.
      // Map the known ones; otherwise surface the backend message.
      const raw = errMsg(err)
      const key = resumeErrorKey(raw)
      setError(key ? t(key) : raw || t('security.rotation_resume.error_fallback'))
      if (key === RESUME_WORDS_REQUIRED_KEY) setPhraseRequired(true)
      // The words stay, so that nobody types all 24 again.
      setPassword('')
      setIsBusy(false)
    } finally {
      await refreshBiometricEnabled()
    }
  }

  if (!open) return null

  return (
    <Modal disableEsc={isBusy} disableBackdrop={isBusy} onClose={() => {}}>
      {/* Enter in the password field clicks the submit button, unless that is
          disabled. */}
      <form
        onSubmit={(event) => {
          event.preventDefault()
          void handleResume()
        }}
        className="flex min-h-0 flex-1 flex-col"
      >
        <Modal.Header>
          <span className="font-title text-xl font-semibold">
            {t('security.rotation_resume.modal_title')}
          </span>
        </Modal.Header>
        <Modal.Body>
          <div className="flex flex-col gap-4">
            {/* Warning banner — copy differs by job kind */}
            <Callout tone="warning">
              {isRevoke === null
                ? t('security.rotation_resume.warning_unknown')
                : isRevoke
                  ? t('security.rotation_resume.warning')
                  : t('security.rotation_resume.warning_rotate')}
            </Callout>
            {isRevoke === null && (
              <p className="text-fg-muted text-sm leading-relaxed">
                {t('security.rotation_resume.nothing_left')}
              </p>
            )}

            {/* Busy state is surfaced by the footer button's loading spinner. */}
            {!isBusy && (
              <>
                {/* Current password */}
                <div className="flex flex-col gap-1">
                  <label className="text-fg-muted text-xs font-medium">
                    {t('security.rotation_resume.password_label')}
                  </label>
                  <PasswordInput
                    value={password}
                    onChange={setPassword}
                    placeholder={t('security.rotation_resume.password_placeholder')}
                    disabled={isBusy}
                  />
                </div>

                {/* Recovery phrase — only required for REVOKE jobs */}
                {isRevoke !== false && (
                  <div className="flex flex-col gap-1">
                    <label className="text-fg-muted text-xs font-medium">
                      {isRevoke === null && !phraseRequired
                        ? t('security.rotation_resume.passphrase_label_optional')
                        : t('security.rotation_resume.passphrase_label')}
                    </label>
                    <TextInput
                      multiline
                      value={phrase}
                      onChange={(next) => {
                        setPhrase(next)
                        setError('')
                      }}
                      placeholder={t('security.rotation_resume.passphrase_placeholder')}
                      onKeyDown={(event) => {
                        // No words have a line break, so Enter submits here too.
                        // 229: an input method takes the key.
                        if (event.key !== 'Enter' || event.nativeEvent.isComposing) return
                        if (event.keyCode === 229 || !canResume) return
                        event.preventDefault()
                        void handleResume()
                      }}
                      rows={3}
                      disabled={isBusy}
                      autoComplete="off"
                      autoCorrect="off"
                      autoCapitalize="off"
                      spellCheck={false}
                      className="resize-none"
                    />
                    <p
                      className={passphraseReady ? 'text-success text-xs' : 'text-fg-muted text-xs'}
                    >
                      {t('security.rotation_resume.passphrase_word_count', { count: wordCount })}
                    </p>
                    {unknownWords.length > 0 && (
                      <p className="text-warning text-xs">
                        {t('security.rotation_resume.passphrase_unknown_words', {
                          words: unknownWords.join(', '),
                        })}
                      </p>
                    )}
                  </div>
                )}
              </>
            )}

            {error && (
              <p role="alert" className="text-danger-text text-xs">
                {error}
              </p>
            )}
          </div>
        </Modal.Body>
        <Modal.Footer>
          <Button type="submit" variant="primary" size="sm" loading={isBusy} disabled={!canResume}>
            {isBusy ? t('security.rotation_resume.resuming') : t('security.rotation_resume.resume')}
          </Button>
        </Modal.Footer>
      </form>
    </Modal>
  )
}
