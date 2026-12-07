import { getCurrentWindow } from '@tauri-apps/api/window'
import { osTraits } from '../../lib/platform'
import { titlebarRowHeight } from '../../lib/windowChrome'
import { useCapabilities } from '../../hooks/useCapabilities'
import { useUiStore } from '../../stores/uiStore'
import { WindowControls } from './WindowControls'

// Linux/Windows draw their own minimize / maximize / close (no native decorations).
const hasCustomControls = osTraits.windowChrome === 'custom-controls'

/**
 * Invisible drag strip that sits at the top of the window and makes the
 * empty area around the macOS traffic-light buttons draggable.
 *
 * Used on screens where the full <TitleBar/> doesn't mount (LockScreen,
 * SetPasswordScreen). Without this, the user can't move the window during
 * password entry — WKWebView doesn't honor `data-tauri-drag-region` or
 * `-webkit-app-region: drag` reliably, so we wire `startDragging()` from
 * `@tauri-apps/api/window` on mousedown.
 *
 * With custom window controls (Linux/Windows) it also renders those controls,
 * in a sibling container above the strip (never inside it: the strip is
 * `aria-hidden`), and a double-click on the strip toggles maximize. The
 * double-click is detected on mousedown (`e.detail === 2`), never with
 * `onDoubleClick`, which GTK/Wayland and Windows often swallow after
 * `startDragging()`.
 *
 * Requires the `core:window:allow-start-dragging` capability permission.
 */
export function WindowDragRegion() {
  const designSystem = useUiStore((s) => s.designSystem)
  const { windowChrome } = useCapabilities()
  const handleMouseDown = (e: React.MouseEvent) => {
    const target = e.target as HTMLElement
    if (target.closest('a, button, input, select, textarea, [role="button"]')) {
      return
    }
    const win = getCurrentWindow()
    const maximize = hasCustomControls && e.detail === 2
    void (maximize ? win.toggleMaximize() : win.startDragging()).catch((err: unknown) => {
      if (import.meta.env.DEV) {
        console.warn(
          `[WindowDragRegion] ${maximize ? 'toggleMaximize' : 'startDragging'}() rejected:`,
          err,
        )
      }
    })
  }

  if (!windowChrome) return null

  const height = titlebarRowHeight(designSystem)
  const strip = (
    <div
      data-testid="window-drag-region"
      onMouseDown={handleMouseDown}
      aria-hidden="true"
      // Shared helper with TitleBar — a mismatch makes the lock screen
      // silently un-draggable in the gap around the native traffic lights.
      className="fixed top-0 right-0 left-0 z-1000 bg-transparent"
      style={{ height }}
    />
  )

  if (!hasCustomControls) return strip

  return (
    <>
      {strip}
      {/* Above the drag strip and the `z-1001` top resize strips. Only the
          buttons take the pointer, so gaps fall through to those strips. */}
      <div className="pointer-events-none fixed top-0 right-0 z-1002" style={{ height }}>
        <WindowControls variant={osTraits.os === 'windows' ? 'windows' : 'adwaita'} />
      </div>
    </>
  )
}
