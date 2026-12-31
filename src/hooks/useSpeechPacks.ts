import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { useCallback, useEffect, useRef, useState } from 'react'
import { errMsg } from '../lib/errMsg'
import {
  cancelSpeechPackDownload,
  deleteSpeechPack,
  downloadSpeechPack,
  listSpeechPacks,
  SPEECH_PACK_STATE_EVENT,
  type SpeechPackListWire,
  type SpeechPackStateEvent,
  type SpeechPackStateWire,
} from '../lib/tauri'

export interface UseSpeechPacksReturn extends SpeechPackListWire {
  /** The first list has arrived, or failed: then both arrays are empty. */
  loaded: boolean
  /** A failure shows as the `error` state of the pack. */
  download: (id: string) => void
  cancel: (id: string) => void
  /** Rejects with a code, e.g. `speech_pack_in_use`. */
  remove: (id: string) => Promise<void>
}

/** Language packs for on-device speech-to-text, with live download states. */
export function useSpeechPacks(): UseSpeechPacksReturn {
  const [list, setList] = useState<SpeechPackListWire & { loaded: boolean }>({
    packs: [],
    languages: [],
    loaded: false,
  })
  /** Number of the newest list request. */
  const requestRef = useRef(0)
  /** Last state from an event or a click, with the request that was newest then. */
  const latestRef = useRef(new Map<string, { request: number; state: SpeechPackStateWire }>())

  const applyState = useCallback((id: string, state: SpeechPackStateWire) => {
    latestRef.current.set(id, { request: requestRef.current, state })
    setList((prev) => ({
      ...prev,
      packs: prev.packs.map((pack) => (pack.id === id ? { ...pack, state } : pack)),
    }))
  }, [])

  const refresh = useCallback(async () => {
    const request = ++requestRef.current
    let next: SpeechPackListWire | null = null
    try {
      next = await listSpeechPacks()
    } catch (e) {
      console.warn('useSpeechPacks: list failed', e)
    }
    if (request !== requestRef.current) return
    if (!next) {
      setList((prev) => ({ ...prev, loaded: true }))
      return
    }
    // The list may have been read before a change that came in while it was on its way.
    const packs = next.packs.map((pack) => {
      const latest = latestRef.current.get(pack.id)
      return latest && latest.request >= request ? { ...pack, state: latest.state } : pack
    })
    setList({ packs, languages: next.languages, loaded: true })
  }, [])

  useEffect(() => {
    let disposed = false
    let unlisten: UnlistenFn | undefined
    void (async () => {
      try {
        const stop = await listen<SpeechPackStateEvent>(SPEECH_PACK_STATE_EVENT, (event) => {
          const { id, state } = event.payload
          applyState(id, state)
          // The sizes of other packs and the pack of a language can change with it.
          if (state.status !== 'downloading') void refresh()
        })
        if (disposed) {
          stop()
          return
        }
        unlisten = stop
      } catch (e) {
        console.warn('useSpeechPacks: subscribe failed', e)
      }
      if (!disposed) void refresh()
    })()
    return () => {
      disposed = true
      unlisten?.()
    }
  }, [applyState, refresh])

  const download = useCallback(
    (id: string) => {
      applyState(id, { status: 'downloading', progress: 0 })
      downloadSpeechPack(id).catch((e) => {
        const code = errMsg(e)
        // Started from another view: show that download.
        if (code === 'speech_pack_downloading') void refresh()
        else applyState(id, { status: 'error', code })
      })
    },
    [applyState, refresh],
  )

  const cancel = useCallback(
    (id: string) => {
      applyState(id, { status: 'not_downloaded' })
      cancelSpeechPackDownload(id).catch(() => void refresh())
    },
    [applyState, refresh],
  )

  return { ...list, download, cancel, remove: deleteSpeechPack }
}
