import { useEffect, useId, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Button } from '../common/Button'
import { Modal } from '../common/Modal'
import { TextInput } from '../common/TextInput'
import { useSetJournalAside } from '../../hooks/useSetJournalAside'
import { osTraits, unlockLabelKeys } from '../../lib/platform'
import { scrollToAlert } from '../../lib/scrollToAlert'

/** Typed to arm the button, as in `UninstallModal`. Not localized, as there. */
const CONFIRM_TOKEN = 'Memlore'

const UNLOCK_LABELS = unlockLabelKeys(osTraits.unlockKind)

/** Exact on purpose: SQLite writes a `-wal` of the new journal that is left
 *  beside the old database over it. */
const UNDO_STEP_KEYS = [
  'boot_file_corrupt.start_again_undo_quit',
  'boot_file_corrupt.start_again_undo_clear',
  'boot_file_corrupt.start_again_undo_move',
  'boot_file_corrupt.start_again_undo_boot',
] as const

interface Props {
  /** The unlock file is missing: the 24 words cannot open the journal. */
  missing: boolean
  onClose: () => void
}

/** Sets the journal of the "Unlock file needs repair" page aside. */
export function StartAgainModal({ missing, onClose }: Props) {
  const { t } = useTranslation('auth')
  const { dataDir, running, errorKey, run } = useSetJournalAside()
  const [typed, setTyped] = useState('')
  const [slow, setSlow] = useState(false)
  const cancelRef = useRef<HTMLButtonElement>(null)
  const confirmId = useId()
  // Nothing is left to set aside: only quitting helps now.
  const isSetAside = errorKey === 'boot_file_corrupt.start_again_error_restart'

  // Cancel is the default, not the field that `Modal` would focus.
  useEffect(() => cancelRef.current?.focus({ preventScroll: true }), [])

  // The label changes at once; the spinner waits, so a quick run does not flash it.
  useEffect(() => {
    if (!running) return
    const timer = setTimeout(() => setSlow(true), 150)
    return () => {
      clearTimeout(timer)
      setSlow(false)
    }
  }, [running])

  return (
    <Modal onClose={onClose} maxWidth={520} disableBackdrop={running} disableEsc={running}>
      <Modal.Header>{t('boot_file_corrupt.start_again_title')}</Modal.Header>

      <Modal.Body className="space-y-4">
        <p className="text-fg text-sm leading-relaxed">
          {t('boot_file_corrupt.start_again_moved')}
        </p>
        {dataDir != null && (
          <div>
            <p className="text-fg-secondary mb-1.5 text-xs font-medium">
              {t('boot_file_corrupt.start_again_folder_label')}
            </p>
            <p className="bg-panel-2 border-border-subtle text-fg-secondary rounded-lg border px-3 py-2 font-mono text-xs wrap-break-word select-text">
              {dataDir}
            </p>
          </div>
        )}
        <p className="text-fg-secondary text-sm leading-relaxed">
          {t('boot_file_corrupt.start_again_next')}
        </p>
        <p className="text-fg text-sm leading-relaxed">
          {t(
            missing
              ? 'boot_file_corrupt.start_again_lost_missing'
              : 'boot_file_corrupt.start_again_lost',
          )}
        </p>
        <p className="text-fg text-sm leading-relaxed">{t(UNLOCK_LABELS.setAside)}</p>
        <div className="text-fg-secondary space-y-1.5 text-sm leading-relaxed">
          <p>{t('boot_file_corrupt.start_again_undo')}</p>
          <ol className="flex list-decimal flex-col gap-1.5 ps-5">
            {UNDO_STEP_KEYS.map((key) => (
              <li key={key} className="ps-1">
                {t(key)}
              </li>
            ))}
          </ol>
        </div>
        <div>
          <label htmlFor={confirmId} className="text-fg-secondary text-sm">
            {t('boot_file_corrupt.start_again_confirm_hint', { token: CONFIRM_TOKEN })}
          </label>
          <TextInput
            id={confirmId}
            className="mt-1.5"
            value={typed}
            onChange={setTyped}
            disabled={running || isSetAside}
            autoComplete="off"
            spellCheck={false}
            placeholder={CONFIRM_TOKEN}
          />
        </div>
        {errorKey != null && (
          <p ref={scrollToAlert} className="text-danger-text text-sm" role="alert">
            {t(errorKey)}
          </p>
        )}
      </Modal.Body>

      <Modal.Footer>
        <Button ref={cancelRef} variant="outline" size="sm" onClick={onClose} disabled={running}>
          {t('boot_file_corrupt.start_again_cancel')}
        </Button>
        <Button
          variant="destructive"
          size="sm"
          disabled={typed !== CONFIRM_TOKEN || running || isSetAside}
          loading={slow}
          onClick={() => void run()}
        >
          {t(
            running
              ? 'boot_file_corrupt.start_again_running'
              : 'boot_file_corrupt.start_again_confirm',
          )}
        </Button>
      </Modal.Footer>
    </Modal>
  )
}
