import { listen } from '@tauri-apps/api/event'
import { useCallback, useEffect, useRef, useState } from 'react'
import { errMsg } from '../lib/errMsg'
import {
  cancelTranscription,
  resolveMedia,
  SPEECH_TRANSCRIBE_PROGRESS_EVENT,
  transcribeMedia,
  type SpeechTranscribeProgressEvent,
} from '../lib/tauri'

export type TranscriptionState =
  | { phase: 'idle' }
  /** The recording is only in the cloud and is being downloaded. */
  | { phase: 'fetching' }
  /** `progress` goes from 0 to 1. */
  | { phase: 'running'; progress: number }
  /** `text` is empty when nobody speaks. */
  | { phase: 'done'; text: string }
  | { phase: 'error'; code: string }

/** A cancelled job keeps its slot for up to about a second. */
const BUSY_RETRY_MS = 200
const BUSY_RETRIES = 15

interface Job {
  id: string
  mediaId: string
  language: string
  isCurrent: () => boolean
  /** Does nothing once the job is not the current one. */
  show: (state: TranscriptionState) => void
}

const cancelJob = (id: string) => void cancelTranscription(id).catch(() => {})

async function runJob({ id, mediaId, language, isCurrent, show }: Job): Promise<string> {
  const unlisten = await listen<SpeechTranscribeProgressEvent>(
    SPEECH_TRANSCRIBE_PROGRESS_EVENT,
    ({ payload }) => {
      if (payload.jobId !== id) return
      if (isCurrent()) show({ phase: 'running', progress: payload.progress })
      // The cancel came before the backend knew the job.
      else cancelJob(id)
    },
  )
  try {
    let busyRetries = 0
    let fetched = false
    while (isCurrent()) {
      try {
        return (await transcribeMedia(id, mediaId, language)).join('\n\n').trim()
      } catch (e) {
        if (!isCurrent()) throw e
        const code = errMsg(e)
        if (code === 'speech_busy' && busyRetries < BUSY_RETRIES) {
          busyRetries++
          await new Promise((resolve) => window.setTimeout(resolve, BUSY_RETRY_MS))
        } else if (code === 'speech_media_not_local' && !fetched) {
          fetched = true
          show({ phase: 'fetching' })
          // Its own error is free text, not a code.
          await resolveMedia(mediaId).catch(() => {
            throw e
          })
          show({ phase: 'running', progress: 0 })
        } else {
          throw e
        }
      }
    }
    throw new Error('speech_cancelled')
  } finally {
    unlisten()
  }
}

/** Turns one stored voice memo into text. The job ends with the component, and
 *  `start` replaces the job before it. The text is only in the returned state. */
export function useTranscription(mediaId: string) {
  const [state, setState] = useState<TranscriptionState>({ phase: 'idle' })
  const currentRef = useRef<string | null>(null)

  const cancel = useCallback(() => {
    const id = currentRef.current
    currentRef.current = null
    if (id) cancelJob(id)
  }, [])

  useEffect(() => cancel, [cancel])

  const start = useCallback(
    (language: string) => {
      cancel()
      const id = crypto.randomUUID()
      currentRef.current = id
      const isCurrent = () => currentRef.current === id
      const show = (next: TranscriptionState) => {
        if (isCurrent()) setState(next)
      }
      const finish = (last: TranscriptionState) => {
        show(last)
        if (isCurrent()) currentRef.current = null
      }
      show({ phase: 'running', progress: 0 })
      runJob({ id, mediaId, language, isCurrent, show }).then(
        (text) => finish({ phase: 'done', text }),
        (e) => finish({ phase: 'error', code: errMsg(e) }),
      )
    },
    [cancel, mediaId],
  )

  return { state, start }
}
