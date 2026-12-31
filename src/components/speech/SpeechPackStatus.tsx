import { AlertCircle } from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { speechPackErrorKey } from '../../lib/speechPacks'
import type { SpeechPackStateWire } from '../../lib/tauri'
import { Button } from '../common/Button'

/** Progress or error of a pack; nothing in the other states.
 *  `name` tells assistive tech which one it is. */
export function SpeechPackStatus({ state, name }: { state: SpeechPackStateWire; name: string }) {
  const { t } = useTranslation('ai')

  if (state.status === 'downloading') {
    return (
      <div className="mt-2">
        <p className="text-fg-muted text-xs tabular-nums">
          {t('speech.downloading', { percent: state.progress })}
        </p>
        <div
          role="progressbar"
          aria-label={name}
          aria-valuenow={state.progress}
          aria-valuemin={0}
          aria-valuemax={100}
          className="bg-border-default mt-1.5 h-1.5 w-full overflow-hidden rounded-full"
        >
          <div
            className="bg-accent h-full rounded-full transition-[width] duration-300 motion-reduce:transition-none"
            style={{ width: `${state.progress}%` }}
          />
        </div>
      </div>
    )
  }
  if (state.status === 'error') return <SpeechPackError code={state.code} />
  return null
}

export function SpeechPackError({ code }: { code: string }) {
  const { t } = useTranslation('ai')
  return (
    <p role="alert" className="text-danger-text mt-2 flex items-start gap-1.5 text-xs">
      <AlertCircle className="mt-0.5 size-3.5 shrink-0" aria-hidden="true" />
      <span>{t(speechPackErrorKey(code))}</span>
    </p>
  )
}

interface SpeechPackActionProps {
  state: SpeechPackStateWire
  name: string
  onDownload: () => void
  onCancel: () => void
}

/** Download, Cancel or Retry; nothing once the pack is ready. */
export function SpeechPackAction({ state, name, onDownload, onCancel }: SpeechPackActionProps) {
  const { t } = useTranslation('ai')
  if (state.status === 'ready') return null

  const downloading = state.status === 'downloading'
  const label = t(
    downloading ? 'speech.cancel' : state.status === 'error' ? 'speech.retry' : 'speech.download',
  )
  return (
    <Button
      variant="secondary"
      size="sm"
      className="shrink-0"
      aria-label={`${label}: ${name}`}
      onClick={downloading ? onCancel : onDownload}
    >
      {label}
    </Button>
  )
}
