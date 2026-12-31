import { Check } from 'lucide-react'
import { useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useSpeechPacks, type UseSpeechPacksReturn } from '../../hooks/useSpeechPacks'
import { getIntlLocale } from '../../lib/dates'
import { normalizeSearchText } from '../../lib/memorySettings'
import { formatBytes } from '../../lib/numbers'
import { speechLanguageList, speechLanguageName } from '../../lib/speechLanguageNames'
import { SPEECH_MODELS } from '../../lib/speechPacks'
import { ModelLicenseLink } from '../ai/ModelLicenseLink'
import { Button } from '../common/Button'
import { Modal } from '../common/Modal'
import { TextInput } from '../common/TextInput'
import { InlineOrb } from '../common/ThinkingOrb'
import { SpeechPackAction, SpeechPackStatus } from './SpeechPackStatus'

/** Same height in every state, so that the dialog does not jump. */
const LIST_BOX = 'border-border-card h-96 min-h-0 rounded-2xl border'

interface SpeechLanguageModalProps {
  /** The stored language code (`useSpeechLanguage`). */
  selected: string | null
  /** A language whose pack is ready was chosen: by a click, or because the download
   *  that the user started here has finished. The modal stays open; call `onClose`'s
   *  handler from here to close it. */
  onSelect: (code: string) => void
  onClose: () => void
}

/** Choose the spoken language, and download its pack. */
export function SpeechLanguageModal({ selected, onSelect, onClose }: SpeechLanguageModalProps) {
  const { t } = useTranslation('ai')
  const speech = useSpeechPacks()
  const [query, setQuery] = useState('')

  return (
    <Modal onClose={onClose} maxWidth={560}>
      <Modal.Header
        description={
          <>
            <p>{t('speech.privacy')}</p>
            <p>{t('speech.limits')}</p>
          </>
        }
      >
        {t('speech.modal_title')}
      </Modal.Header>
      <Modal.Body scroll={false} className="gap-3">
        <TextInput
          type="search"
          value={query}
          onChange={setQuery}
          placeholder={t('speech.search')}
          aria-label={t('speech.search')}
          autoComplete="off"
          spellCheck={false}
          className="shrink-0"
        />
        {!speech.loaded ? (
          <LoadingList />
        ) : speech.languages.length === 0 ? (
          <ListMessage text={t('speech.unavailable')} />
        ) : (
          <LanguageList speech={speech} selected={selected} query={query} onSelect={onSelect} />
        )}
        <p className="text-fg-muted flex shrink-0 flex-wrap items-center gap-x-2 gap-y-1 text-xs">
          <span>{t('speech.source', { name: SPEECH_MODELS.name })}</span>
          <ModelLicenseLink spdx={SPEECH_MODELS.licenseSpdx} url={SPEECH_MODELS.url} />
        </p>
      </Modal.Body>
      <Modal.Footer>
        <Button size="sm" onClick={onClose}>
          {t('speech.done')}
        </Button>
      </Modal.Footer>
    </Modal>
  )
}

function ListMessage({ text }: { text: string }) {
  return (
    <div className={`${LIST_BOX} text-fg-muted flex items-center justify-center px-4 text-sm`}>
      {text}
    </div>
  )
}

/** The orb shows only when loading takes a moment. */
function LoadingList() {
  const { t } = useTranslation('ai')
  const [slow, setSlow] = useState(false)
  useEffect(() => {
    const timer = window.setTimeout(() => setSlow(true), 150)
    return () => window.clearTimeout(timer)
  }, [])
  return (
    <div className={`${LIST_BOX} text-fg-muted flex items-center justify-center`} aria-busy="true">
      {slow && <InlineOrb state="searching" aria-label={t('speech.loading')} />}
    </div>
  )
}

interface LanguageListProps {
  speech: UseSpeechPacksReturn
  selected: string | null
  query: string
  onSelect: (code: string) => void
}

function LanguageList({ speech, selected, query, onSelect }: LanguageListProps) {
  const { packs, languages, download, cancel } = speech
  const { t, i18n } = useTranslation('ai')
  const locale = getIntlLocale(i18n.language)
  const packById = useMemo(() => new Map(packs.map((pack) => [pack.id, pack])), [packs])

  // Selected, installed, the rest: as it was on opening, so that no row moves under
  // the pointer when a download ends or another language is chosen.
  const [rank] = useState(
    () =>
      new Map(
        languages.map(({ code, packId }) => [
          code,
          code === selected ? 0 : packById.get(packId)?.state.status === 'ready' ? 1 : 2,
        ]),
      ),
  )
  const rows = useMemo(
    () =>
      languages
        .map(({ code, packId }) => {
          const name = speechLanguageName(code, locale)
          const english = speechLanguageName(code, 'en')
          return { code, packId, name, text: normalizeSearchText(`${name} ${english} ${code}`) }
        })
        .sort(
          (a, b) =>
            (rank.get(a.code) ?? 2) - (rank.get(b.code) ?? 2) ||
            a.name.localeCompare(b.name, locale),
        ),
    [languages, locale, rank],
  )
  const needle = normalizeSearchText(query.trim())
  const matches = rows.filter((row) => row.text.includes(needle))

  /** The language whose download was started last in this dialog: it becomes the
   *  chosen one when it is ready. */
  const wantedRef = useRef<string | null>(null)
  useEffect(() => {
    const wanted = languages.find(({ code }) => code === wantedRef.current)
    if (!wanted || packById.get(wanted.packId)?.state.status !== 'ready') return
    wantedRef.current = null
    onSelect(wanted.code)
  }, [languages, packById, onSelect])

  if (matches.length === 0) return <ListMessage text={t('speech.no_match')} />

  return (
    <ul className={`${LIST_BOX} divide-border-default divide-y overflow-y-auto`}>
      {matches.map(({ code, packId, name }) => {
        const pack = packById.get(packId)
        if (!pack) return null
        const isSelected = code === selected
        const check = (
          <span className="flex size-4 shrink-0 items-center justify-center">
            {isSelected && <Check className="text-accent size-4" aria-hidden="true" />}
          </span>
        )

        if (pack.state.status === 'ready') {
          return (
            <li key={code}>
              <button
                type="button"
                aria-pressed={isSelected}
                onClick={() => {
                  wantedRef.current = null
                  onSelect(code)
                }}
                className="hover:bg-surface-row-hover flex w-full cursor-pointer items-center gap-3 px-4 py-3 text-left transition-colors duration-(--motion-duration-fast) ease-(--motion-ease-out-expo) motion-reduce:transition-none"
              >
                {check}
                <span className="text-fg min-w-0 flex-1 text-sm font-medium">{name}</span>
                <span className="text-fg-muted shrink-0 text-xs">{t('speech.installed')}</span>
              </button>
            </li>
          )
        }

        const others = pack.languages.filter((other) => other !== code)
        return (
          <li key={code} className="flex items-start gap-3 px-4 py-3">
            <span className="mt-0.5">{check}</span>
            <div className="min-w-0 flex-1">
              <p className="text-fg text-sm font-medium">{name}</p>
              <p className="text-fg-muted mt-0.5 text-xs">
                {isSelected && `${t('speech.not_installed')} · `}
                {formatBytes(pack.downloadBytes)}
                {others.length > 0 &&
                  ` · ${t('speech.pack_others', { languages: speechLanguageList(others, locale) })}`}
              </p>
              <SpeechPackStatus state={pack.state} name={name} />
            </div>
            <SpeechPackAction
              state={pack.state}
              name={name}
              onDownload={() => {
                wantedRef.current = code
                download(packId)
              }}
              onCancel={() => {
                const wanted = languages.find((language) => language.code === wantedRef.current)
                if (wanted?.packId === packId) wantedRef.current = null
                cancel(packId)
              }}
            />
          </li>
        )
      })}
    </ul>
  )
}
