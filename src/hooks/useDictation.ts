import type { Editor } from '@tiptap/core'
import { useCallback, useEffect, useSyncExternalStore } from 'react'
import {
  beginDictation,
  dictationViewOf,
  dismissDictationNotice,
  finishActiveDictation,
  stopActiveDictation,
  subscribeDictation,
} from '../lib/dictation'

/** The dictation of one editor, for a component that only shows it. */
export function useDictationView(editor: Editor | null) {
  const view = useSyncExternalStore(subscribeDictation, () => dictationViewOf(editor))
  return { view, stop: stopActiveDictation, dismiss: dismissDictationNotice }
}

/** The dictation of one editor, for its control. */
export function useDictation(editor: Editor | null) {
  const shown = useDictationView(editor)

  // The microphone never stays open without its control.
  useEffect(
    () => () => {
      const { state } = dictationViewOf(editor)
      if (state === 'active') finishActiveDictation('left')
      else if (state !== 'idle') dismissDictationNotice()
    },
    [editor],
  )

  const start = useCallback(
    (language: string, onPhraseInserted: () => void) => {
      if (editor) beginDictation({ editor, language, onPhraseInserted })
    },
    [editor],
  )

  return { ...shown, start }
}
