import { AlertCircle } from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import {
  findSpeechLanguage,
  setSpeechLanguage,
  useSpeechLanguage,
} from '../../hooks/useSpeechLanguage'
import { useSpeechPacks } from '../../hooks/useSpeechPacks'
import { useTranscription, type TranscriptionState } from '../../hooks/useTranscription'
import { getIntlLocale } from '../../lib/dates'
import { speechLanguageName } from '../../lib/speechLanguageNames'
import { toast } from '../../lib/toast'
import { Button } from '../common/Button'
import { ConfirmDialog } from '../common/ConfirmDialog'
import { Modal } from '../common/Modal'
import { TextInput } from '../common/TextInput'
import { InlineOrb } from '../common/ThinkingOrb'
import { SpeechLanguageModal } from '../speech/SpeechLanguageModal'

/** Same height in every state, so that the dialog does not jump. */
const BOX_HEIGHT = 'h-80 min-h-0'

const ERROR_KEYS: Record<string, string> = {
  speech_media_not_found: 'transcribe.error.not_found',
  speech_media_not_local: 'transcribe.error.fetch',
  speech_audio_unsupported: 'transcribe.unsupported',
  speech_audio_read: 'transcribe.error.read',
  speech_audio_too_long: 'transcribe.error.too_long',
  speech_model_load: 'transcribe.error.model',
  speech_language: 'transcribe.error.pack',
  speech_pack_not_ready: 'transcribe.error.pack',
  speech_busy: 'transcribe.error.busy',
  speech_cancelled: 'transcribe.error.stopped',
}

/** Errors that a second try cannot change. */
const FINAL_ERRORS = new Set([
  'speech_media_not_found',
  'speech_audio_unsupported',
  'speech_audio_too_long',
  'speech_language',
  'speech_pack_not_ready',
])

interface TranscribeModalProps {
  mediaId: string
  onInsert: (text: string) => void
  onClose: () => void
}

/** Turns a voice memo into text that the user corrects and inserts. The text is
 *  only in this dialog until then, and unmounting it cancels the job. */
export function TranscribeModal({ mediaId, onInsert, onClose }: TranscribeModalProps) {
  const { t, i18n } = useTranslation('editor')
  const { packs, languages, loaded } = useSpeechPacks()
  const stored = findSpeechLanguage(useSpeechLanguage(), languages)
  const storedReady = packs.find((pack) => pack.id === stored?.packId)?.state.status === 'ready'
  const { state, start } = useTranscription(mediaId)
  /** The language of the last run. */
  const [language, setLanguage] = useState<string | null>(null)
  /** The text once the user has changed it. */
  const [edited, setEdited] = useState<string | null>(null)
  const [choosing, setChoosing] = useState(false)
  /** What to do once the user has agreed to lose the changes. */
  const [confirming, setConfirming] = useState<'close' | 'language' | null>(null)

  const result = state.phase === 'done' ? state.text : ''
  const text = edited ?? result
  const hasEdits = edited !== null && edited !== result

  const transcribe = useCallback(
    (code: string) => {
      setLanguage(code)
      setEdited(null)
      start(code)
    },
    [start],
  )

  // Once, as soon as the packs are known: start, or ask for the language first.
  const openedRef = useRef(false)
  useEffect(() => {
    if (!loaded || openedRef.current) return
    openedRef.current = true
    // eslint-disable-next-line react-hooks/set-state-in-effect -- one shot: starts the backend job
    if (stored && storedReady) transcribe(stored.code)
    else setChoosing(true)
  }, [loaded, stored, storedReady, transcribe])

  const handleSelect = (code: string) => {
    setChoosing(false)
    setSpeechLanguage(code).catch(() => toast(t('speech.error.save', { ns: 'ai' })))
    if (code !== language || state.phase === 'error') transcribe(code)
  }

  const requestClose = () => {
    if (hasEdits) setConfirming('close')
    else onClose()
  }

  // Before the first run there is nothing to show behind the language dialog.
  const showMain = !(choosing && language === null)

  return (
    <>
      {showMain && (
        <Modal
          onClose={requestClose}
          maxWidth={560}
          disableEsc={choosing || confirming !== null}
          // A stray click must not throw away a finished transcript.
          disableBackdrop={result !== '' || choosing || confirming !== null}
        >
          <Modal.Header description={t('transcribe.hint')}>{t('transcribe.title')}</Modal.Header>
          <Modal.Body scroll={false} className="gap-3">
            <div className="flex shrink-0 items-center justify-between gap-3">
              <p className="text-fg-secondary min-w-0 text-sm">
                {language !== null &&
                  t('transcribe.language', {
                    language: speechLanguageName(language, getIntlLocale(i18n.language)),
                  })}
              </p>
              <Button
                variant="secondary"
                size="sm"
                className="shrink-0"
                disabled={language === null}
                onClick={() => (hasEdits ? setConfirming('language') : setChoosing(true))}
              >
                {t('transcribe.change_language')}
              </Button>
            </div>
            {result ? (
              <TextInput
                multiline
                value={text}
                onChange={setEdited}
                aria-label={t('transcribe.text')}
                className={`${BOX_HEIGHT} resize-none`}
              />
            ) : (
              <div
                className={`${BOX_HEIGHT} border-border-default flex flex-col items-center justify-center gap-3 rounded-xl border px-6 text-center`}
              >
                <TranscriptionStatus state={state} />
              </div>
            )}
          </Modal.Body>
          <Modal.Footer>
            <Button variant="secondary" size="sm" onClick={requestClose}>
              {t('voice_memo.close')}
            </Button>
            {state.phase === 'error' && language !== null && !FINAL_ERRORS.has(state.code) && (
              <Button size="sm" onClick={() => transcribe(language)}>
                {t('transcribe.retry')}
              </Button>
            )}
            {result && (
              <Button size="sm" disabled={!text.trim()} onClick={() => onInsert(text)}>
                {t('transcribe.insert')}
              </Button>
            )}
          </Modal.Footer>
        </Modal>
      )}
      {choosing && (
        <SpeechLanguageModal
          selected={language ?? stored?.code ?? null}
          onSelect={handleSelect}
          onClose={() => (language === null ? onClose() : setChoosing(false))}
        />
      )}
      <ConfirmDialog
        open={confirming !== null}
        title={t('transcribe.discard_title')}
        description={t('transcribe.discard_description')}
        confirmLabel={t('transcribe.discard_confirm')}
        onConfirm={() => (confirming === 'language' ? setChoosing(true) : onClose())}
        onClose={() => setConfirming(null)}
      />
    </>
  )
}

/** Everything but a transcript: waiting, no speech, or an error. */
function TranscriptionStatus({ state }: { state: TranscriptionState }) {
  const { t } = useTranslation('editor')

  if (state.phase === 'error') {
    return (
      <p role="alert" className="text-danger-text flex items-start gap-1.5 text-sm">
        <AlertCircle className="mt-0.5 size-4 shrink-0" aria-hidden="true" />
        <span>{t(ERROR_KEYS[state.code] ?? 'transcribe.error.unknown')}</span>
      </p>
    )
  }
  if (state.phase === 'done') {
    return (
      <p role="status" className="text-fg-muted text-sm">
        {t('transcribe.no_speech')}
      </p>
    )
  }
  if (state.phase === 'running') {
    const percent = Math.round(state.progress * 100)
    return (
      <>
        <p className="text-fg-muted text-sm tabular-nums">
          {t('transcribe.progress', { percent })}
        </p>
        <div
          role="progressbar"
          aria-label={t('transcribe.title')}
          aria-valuenow={percent}
          aria-valuemin={0}
          aria-valuemax={100}
          className="bg-border-default h-1.5 w-full max-w-80 overflow-hidden rounded-full"
        >
          <div
            className="bg-accent h-full rounded-full transition-[width] duration-300 motion-reduce:transition-none"
            style={{ width: `${percent}%` }}
          />
        </div>
      </>
    )
  }
  return (
    <>
      <SlowOrb key={state.phase} />
      {state.phase === 'fetching' && (
        <p role="status" className="text-fg-muted text-sm">
          {t('transcribe.fetching')}
        </p>
      )}
    </>
  )
}

/** Shows only when the wait takes a moment. Keeps its place until then. */
function SlowOrb() {
  const [slow, setSlow] = useState(false)
  useEffect(() => {
    const timer = window.setTimeout(() => setSlow(true), 150)
    return () => window.clearTimeout(timer)
  }, [])
  return (
    <span className="text-fg-muted flex size-5 items-center justify-center" aria-busy="true">
      {slow && <InlineOrb state="searching" aria-hidden />}
    </span>
  )
}
