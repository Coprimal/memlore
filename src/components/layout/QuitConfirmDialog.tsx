import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { ConfirmDialog } from '../common/ConfirmDialog'
import { flushAndQuit } from '../../hooks/useMenuEvents'
import { osTraits } from '../../lib/platform'
import { REQUEST_QUIT_EVENT, type QuitReason } from '../../lib/requestCloseActiveTab'

/**
 * Confirms app quit when the user tries to close the last open tab (⌘W /
 * Window → Close Tab) or, on macOS, the window (red button). Listens for
 * `memlore:request-quit` from `requestQuit`. Mount at the App root so it works
 * on the lock screen and other non-shell states where tab shortcuts still run.
 */
export function QuitConfirmDialog() {
  const { t } = useTranslation('nav')
  const [reason, setReason] = useState<QuitReason | null>(null)

  useEffect(() => {
    const onRequestQuit = (e: Event) =>
      setReason((e as CustomEvent<{ reason: QuitReason }>).detail.reason)
    window.addEventListener(REQUEST_QUIT_EVENT, onRequestQuit)
    return () => window.removeEventListener(REQUEST_QUIT_EVENT, onRequestQuit)
  }, [])

  return (
    <ConfirmDialog
      open={reason !== null}
      title={t('titlebar.quit_confirm.title')}
      description={
        reason === 'window'
          ? t('titlebar.quit_confirm.window_description')
          : t('titlebar.quit_confirm.description')
      }
      confirmLabel={t('titlebar.quit_confirm.confirm')}
      onConfirm={() => {
        // On macOS `close()` would only raise the close request that asks again.
        if (osTraits.windowChrome === 'overlay-traffic-lights') {
          void flushAndQuit().catch((e) => console.error('[quit] quit failed', e))
          return
        }
        void getCurrentWindow()
          .close()
          .catch((err: unknown) => {
            if (import.meta.env.DEV) {
              console.warn('[QuitConfirmDialog] window.close() rejected:', err)
            }
          })
      }}
      onClose={() => setReason(null)}
    />
  )
}
