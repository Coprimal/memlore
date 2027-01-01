import { useEffect, useState } from 'react'
import { isWindows } from '../lib/platform'
import { webviewProblems } from '../lib/tauri'

/**
 * What the Windows build could not turn off or clear in WebView2 (stored form
 * data, browser keys, crash reports), for the About page. Empty everywhere else.
 */
export function useWebviewProblems(): string[] {
  const [problems, setProblems] = useState<string[]>([])

  useEffect(() => {
    if (!isWindows()) return
    let alive = true
    webviewProblems()
      .then((answer) => {
        if (alive && Array.isArray(answer)) setProblems(answer)
      })
      .catch(() => {})
    return () => {
      alive = false
    }
  }, [])

  return problems
}
