import { useEffect, useState, type MouseEvent } from 'react'
import { useTranslation } from 'react-i18next'
import {
  autoUpdate,
  flip,
  FloatingPortal,
  offset,
  shift,
  useDismiss,
  useFloating,
  useInteractions,
} from '@floating-ui/react'
import type { Editor } from '@tiptap/react'
import { AlertCircle, Check, ChevronDown, Mic, MicOff, Square } from 'lucide-react'
import { useDictation, useDictationView } from '../../hooks/useDictation'
import {
  findSpeechLanguage,
  setSpeechLanguage,
  useSpeechLanguage,
} from '../../hooks/useSpeechLanguage'
import { useSpeechPacks } from '../../hooks/useSpeechPacks'
import { cn } from '../../lib/cn'
import { getIntlLocale } from '../../lib/dates'
import { speechLanguageName } from '../../lib/speechLanguageNames'
import { toast } from '../../lib/toast'
import { Button } from '../common/Button'
import { Tooltip } from '../common/Tooltip'
import { SpeechLanguageModal } from '../speech/SpeechLanguageModal'

const ERROR_KEYS: Record<string, string> = {
  microphone_in_use: 'dictation.error.microphone_in_use',
  microphone_unavailable: 'dictation.error.microphone_unavailable',
  speech_busy: 'transcribe.error.busy',
  speech_model_load: 'transcribe.error.model',
  speech_language: 'transcribe.error.pack',
  speech_pack_not_ready: 'transcribe.error.pack',
}

/** The language dialog answers these. */
const LANGUAGE_ERRORS = ['speech_language', 'speech_pack_not_ready']

/** The editor keeps its focus and its caret. */
const keepEditorFocus = (event: MouseEvent) => event.preventDefault()

const MENU_ROW_CLASS =
  'text-fg hover:bg-surface-subtle flex min-h-9 w-full cursor-pointer items-center gap-2.5 rounded-lg border-none bg-transparent px-2.5 py-1.5 text-left text-sm font-medium'

interface DictationControlProps {
  editor: Editor
  /** See `DictationOptions.onPhraseInserted`. */
  onPhraseInserted?: () => void
}

/** The microphone button of the footer, with the menu of the spoken language. Only
 *  a click on the microphone starts a dictation, never the choice of a language. */
export function DictationControl({ editor, onPhraseInserted }: DictationControlProps) {
  const { t, i18n } = useTranslation('editor')
  const { view, start, stop, dismiss } = useDictation(editor)
  const { packs, languages, loaded } = useSpeechPacks()
  const code = useSpeechLanguage()
  const [showMenu, setShowMenu] = useState(false)
  /** The language dialog is open; what opened it. */
  const [choosing, setChoosing] = useState<'mic' | 'menu' | null>(null)

  const active = view.state === 'active'
  const stopping = active && view.phase === 'stopping'
  const locale = getIntlLocale(i18n.language)
  const readyPacks = new Set(
    packs.filter(({ state }) => state.status === 'ready').map(({ id }) => id),
  )
  const chosen = findSpeechLanguage(code, languages)

  const { refs, floatingStyles, context } = useFloating({
    open: showMenu,
    onOpenChange: setShowMenu,
    placement: 'top-start',
    whileElementsMounted: autoUpdate,
    middleware: [
      offset(6),
      flip({ fallbackPlacements: ['top-end', 'bottom-start', 'bottom-end'] }),
      shift({ padding: 8 }),
    ],
  })
  const { getReferenceProps, getFloatingProps } = useInteractions([useDismiss(context)])

  // The packs were not known yet at the click, or one was deleted since.
  const needsLanguage = view.state === 'error' && LANGUAGE_ERRORS.includes(view.code)
  useEffect(() => {
    if (!needsLanguage) return
    dismiss()
    setChoosing('mic')
  }, [needsLanguage, dismiss])

  const handleMic = () => {
    if (active) return stop()
    // While the packs are loading, the backend checks the language.
    if (code === null || (loaded && !(chosen && readyPacks.has(chosen.packId)))) {
      return setChoosing('mic')
    }
    start(code, () => onPhraseInserted?.())
  }

  const choose = (next: string) => {
    const fromMic = choosing === 'mic'
    setShowMenu(false)
    setChoosing(null)
    setSpeechLanguage(next).then(
      () => fromMic && toast(t('dictation.press_to_start'), { duration: 4000 }),
      () => toast(t('speech.error.save', { ns: 'ai' })),
    )
  }

  const micLabel = active ? t('dictation.stop') : t('dictation.start')

  return (
    <div className="flex shrink-0 items-center">
      <Tooltip content={micLabel} placement="top">
        <Button
          variant="ghost"
          size="sm"
          icon={
            active ? (
              <Square className="size-3.5 fill-current" aria-hidden />
            ) : (
              <Mic className="size-4" aria-hidden />
            )
          }
          active={active}
          loading={stopping}
          aria-label={micLabel}
          aria-pressed={active}
          onMouseDown={keepEditorFocus}
          onClick={handleMic}
          className="rounded-lg"
        />
      </Tooltip>

      <div ref={refs.setReference} className="shrink-0" {...getReferenceProps()}>
        <Tooltip content={t('dictation.language')} placement="top" disabled={showMenu}>
          <Button
            variant="ghost"
            size="sm"
            icon={<ChevronDown className="size-3" aria-hidden />}
            active={showMenu && !active}
            disabled={active}
            aria-label={t('dictation.language')}
            aria-haspopup="menu"
            aria-expanded={showMenu && !active}
            onClick={() => setShowMenu((open) => !open)}
            className="w-5 rounded-lg"
          />
        </Tooltip>
      </div>

      {showMenu && !active && (
        <FloatingPortal>
          <div
            ref={refs.setFloating}
            style={floatingStyles}
            role="menu"
            aria-label={t('dictation.language')}
            className="border-border-default bg-elevated z-50 max-h-80 w-55 overflow-y-auto rounded-xl border p-1.5 shadow-lg"
            {...getFloatingProps()}
          >
            {languages
              .filter(({ packId }) => readyPacks.has(packId))
              .map((language) => ({
                code: language.code,
                name: speechLanguageName(language.code, locale),
              }))
              .sort((a, b) => a.name.localeCompare(b.name, locale))
              .map((language) => (
                <button
                  key={language.code}
                  type="button"
                  role="menuitemradio"
                  aria-checked={language.code === code}
                  onClick={() => choose(language.code)}
                  className={MENU_ROW_CLASS}
                >
                  <span className="grid size-4 shrink-0 place-items-center">
                    {language.code === code && (
                      <Check className="text-accent size-4" aria-hidden="true" />
                    )}
                  </span>
                  <span className="min-w-0 flex-1">{language.name}</span>
                </button>
              ))}
            <button
              type="button"
              role="menuitem"
              onClick={() => {
                setShowMenu(false)
                setChoosing('menu')
              }}
              className={MENU_ROW_CLASS}
            >
              <span className="size-4 shrink-0" />
              <span className="min-w-0 flex-1">{t('dictation.more_languages')}</span>
            </button>
          </div>
        </FloatingPortal>
      )}

      {choosing !== null && (
        <SpeechLanguageModal
          selected={chosen?.code ?? null}
          onSelect={choose}
          onClose={() => setChoosing(null)}
        />
      )}
    </div>
  )
}

/** What the dictation of this editor does, directly above the footer. */
export function DictationBar({ editor }: { editor: Editor }) {
  const { t, i18n } = useTranslation('editor')
  const { view, stop, dismiss } = useDictationView(editor)

  if (view.state === 'idle') return null

  if (view.state !== 'active') {
    const isError = view.state === 'error'
    const Icon = isError ? AlertCircle : MicOff
    return (
      <div className="bg-panel-2 border-border-default flex shrink-0 items-start gap-3 border-t px-4 py-2 text-sm">
        <p
          role={isError ? 'alert' : 'status'}
          className={cn(
            'flex min-w-0 flex-1 items-start gap-1.5 py-0.5',
            isError ? 'text-danger-text' : 'text-fg-secondary',
          )}
        >
          <Icon className="mt-0.5 size-4 shrink-0" aria-hidden="true" />
          <span>
            {isError
              ? t(ERROR_KEYS[view.code] ?? 'transcribe.error.unknown')
              : t(`dictation.ended.${view.reason}`)}
          </span>
        </p>
        <Button
          variant="ghost"
          size="xs"
          className="shrink-0"
          onMouseDown={keepEditorFocus}
          onClick={dismiss}
        >
          {t('voice_memo.dismiss')}
        </Button>
      </div>
    )
  }

  const { phase, language, interim, noSound } = view
  return (
    <div className="bg-panel-2 border-border-default shrink-0 border-t px-4 py-2 text-sm">
      <div className="flex items-center gap-3">
        <p className="text-fg flex min-w-0 flex-1 items-center gap-2 font-medium">
          <span
            className={cn(
              'size-2 shrink-0 rounded-full',
              phase === 'running' ? 'bg-danger motion-safe:animate-pulse' : 'bg-fg-muted',
            )}
            aria-hidden="true"
          />
          <span className="truncate">
            {phase === 'running'
              ? t('dictation.listening', {
                  language: speechLanguageName(language, getIntlLocale(i18n.language)),
                })
              : t(`dictation.${phase}`)}
          </span>
        </p>
        <Button
          variant="secondary"
          size="xs"
          className="shrink-0"
          disabled={phase === 'stopping'}
          onMouseDown={keepEditorFocus}
          onClick={stop}
        >
          {t('dictation.stop_short')}
        </Button>
      </div>
      {/* Always two lines high, so that the entry above does not jump with each phrase. */}
      {noSound ? (
        <p role="status" className="text-warning-text mt-1 flex min-h-10 items-start gap-1.5">
          <MicOff className="mt-0.5 size-4 shrink-0" aria-hidden="true" />
          <span>{t('dictation.no_sound')}</span>
        </p>
      ) : (
        // A longer text loses its beginning.
        <div className="mt-1 flex h-10 flex-col justify-end overflow-hidden">
          <p dir="auto" className="text-fg-secondary min-h-10 shrink-0 leading-5 wrap-break-word">
            {interim}
          </p>
        </div>
      )}
    </div>
  )
}
