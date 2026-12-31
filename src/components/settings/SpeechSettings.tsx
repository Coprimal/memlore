import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import {
  findSpeechLanguage,
  setSpeechLanguage,
  useSpeechLanguage,
} from '../../hooks/useSpeechLanguage'
import { useSpeechPacks } from '../../hooks/useSpeechPacks'
import { getIntlLocale } from '../../lib/dates'
import { errMsg } from '../../lib/errMsg'
import { formatBytes } from '../../lib/numbers'
import { speechLanguageList, speechLanguageName } from '../../lib/speechLanguageNames'
import type { SpeechPackWire } from '../../lib/tauri'
import { toast } from '../../lib/toast'
import { Button } from '../common/Button'
import { ConfirmDialog } from '../common/ConfirmDialog'
import { SpeechLanguageModal } from '../speech/SpeechLanguageModal'
import { SpeechPackAction, SpeechPackError, SpeechPackStatus } from '../speech/SpeechPackStatus'
import { SettingsRow } from './SettingsRow'

/** Body of the "Speech to text" card: the spoken language and its packs. */
export function SpeechSettings() {
  const { t, i18n } = useTranslation('ai')
  const locale = getIntlLocale(i18n.language)
  const { packs, languages, loaded, download, cancel, remove } = useSpeechPacks()
  const language = findSpeechLanguage(useSpeechLanguage(), languages)
  const [choosing, setChoosing] = useState(false)
  const [confirming, setConfirming] = useState<SpeechPackWire | null>(null)
  const [removeError, setRemoveError] = useState<{ id: string; code: string } | null>(null)

  // Not only the ready ones: a download goes on after the dialog has closed.
  const shownPacks = packs.filter((pack) => pack.state.status !== 'not_downloaded')
  const languageReady = packs.find((pack) => pack.id === language?.packId)?.state.status === 'ready'

  function select(code: string) {
    setSpeechLanguage(code).catch(() => toast(t('speech.error.save')))
  }

  async function handleRemove(pack: SpeechPackWire) {
    setRemoveError(null)
    try {
      await remove(pack.id)
    } catch (e) {
      setRemoveError({ id: pack.id, code: errMsg(e) })
    }
  }

  return (
    <>
      <div className="text-fg-muted text-xs leading-relaxed">
        <p>{t('speech.privacy')}</p>
        <p>{t('speech.limits')}</p>
      </div>

      {loaded && languages.length === 0 ? (
        <p className="text-fg-muted text-sm">{t('speech.unavailable')}</p>
      ) : (
        <SettingsRow
          className="py-0"
          divider={false}
          title={t('speech.language')}
          hint={
            language
              ? `${speechLanguageName(language.code, locale)}${
                  languageReady ? '' : ` · ${t('speech.not_installed')}`
                }`
              : loaded
                ? t('speech.not_chosen')
                : '\u00a0'
          }
        >
          <Button variant="secondary" size="sm" onClick={() => setChoosing(true)}>
            {t('speech.choose')}
          </Button>
        </SettingsRow>
      )}

      {shownPacks.length > 0 && (
        <ul
          aria-label={t('speech.packs')}
          className="divide-border-default border-border-default divide-y border-t"
        >
          {shownPacks.map((pack) => {
            const { state } = pack
            const name = speechLanguageList(pack.languages, locale)
            return (
              <li key={pack.id} className="flex items-center gap-4 py-3 last:pb-0">
                <div className="min-w-0 flex-1">
                  <p className="text-fg text-sm">{name}</p>
                  <p className="text-fg-muted mt-0.5 text-xs">
                    {formatBytes(
                      state.status === 'ready' ? pack.installedBytes : pack.downloadBytes,
                    )}
                  </p>
                  <SpeechPackStatus state={state} name={name} />
                  {removeError?.id === pack.id && <SpeechPackError code={removeError.code} />}
                </div>
                {state.status === 'ready' ? (
                  <Button
                    variant="destructive"
                    size="sm"
                    className="shrink-0"
                    aria-label={`${t('speech.delete')}: ${name}`}
                    onClick={() => {
                      setRemoveError(null)
                      setConfirming(pack)
                    }}
                  >
                    {t('speech.delete')}
                  </Button>
                ) : (
                  <SpeechPackAction
                    state={state}
                    name={name}
                    onDownload={() => download(pack.id)}
                    onCancel={() => cancel(pack.id)}
                  />
                )}
              </li>
            )
          })}
        </ul>
      )}

      {choosing && (
        <SpeechLanguageModal
          selected={language?.code ?? null}
          onSelect={select}
          onClose={() => setChoosing(false)}
        />
      )}
      <ConfirmDialog
        open={confirming !== null}
        title={t('speech.delete_title')}
        description={t(
          confirming?.id === language?.packId
            ? 'speech.delete_description_chosen'
            : 'speech.delete_description',
          { languages: speechLanguageList(confirming?.languages ?? [], locale) },
        )}
        confirmLabel={t('speech.delete')}
        onConfirm={() => (confirming ? handleRemove(confirming) : undefined)}
        onClose={() => setConfirming(null)}
      />
    </>
  )
}
