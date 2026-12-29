import { getCurrentWindow } from '@tauri-apps/api/window'
import { useWindowMaximized } from '../../hooks/useWindowMaximized'
import { cn } from '../../lib/cn'
import { osTraits } from '../../lib/platform'

// String literals, not Tauri's `ResizeDirection` type: the web shim and the
// demo mock do not export it.
const HANDLES = [
  // Edges first, corners after, so a corner wins where they meet.
  { direction: 'North', className: 'top-0 right-1.5 left-1.5 z-1001 h-1.5 cursor-n-resize' },
  { direction: 'South', className: 'right-1.5 bottom-0 left-1.5 z-50 h-1.5 cursor-s-resize' },
  { direction: 'West', className: 'top-1.5 bottom-1.5 left-0 z-50 w-1.5 cursor-w-resize' },
  { direction: 'East', className: 'top-1.5 right-0 bottom-1.5 z-50 w-1.5 cursor-e-resize' },
  { direction: 'NorthWest', className: 'top-0 left-0 z-1001 size-1.5 cursor-nw-resize' },
  { direction: 'NorthEast', className: 'top-0 right-0 z-1001 size-1.5 cursor-ne-resize' },
  { direction: 'SouthWest', className: 'bottom-0 left-0 z-50 size-1.5 cursor-sw-resize' },
  { direction: 'SouthEast', className: 'right-0 bottom-0 z-50 size-1.5 cursor-se-resize' },
] as const

type ResizeHandleDirection = (typeof HANDLES)[number]['direction']

function startResize(direction: ResizeHandleDirection) {
  void getCurrentWindow()
    .startResizeDragging(direction)
    .catch((err: unknown) => {
      if (import.meta.env.DEV) {
        console.warn('[WindowResizeHandles] startResizeDragging() rejected:', err)
      }
    })
}

function ResizeHandles() {
  const maximized = useWindowMaximized()
  if (maximized) return null

  return (
    <>
      {HANDLES.map(({ direction, className }) => (
        <div
          key={direction}
          aria-hidden="true"
          className={cn('fixed', className)}
          onPointerDown={() => startResize(direction)}
          // The press must not start a text selection: on XWayland the pointer
          // move at the end of an outward drag selected the whole page.
          onMouseDown={(e) => e.preventDefault()}
        />
      ))}
    </>
  )
}

/**
 * Invisible 6 px resize strips on the window's edges and corners, for windows
 * without native decorations (`custom-controls`: Wayland gives an undecorated
 * window no resize borders). The top strip and top corners sit above the
 * `WindowDragRegion` strip (`z-1000`) and below the window controls
 * (`z-1002`). Hidden while the window is maximized; nothing renders on macOS
 * or the web.
 */
export function WindowResizeHandles() {
  if (osTraits.windowChrome !== 'custom-controls') return null
  return <ResizeHandles />
}
