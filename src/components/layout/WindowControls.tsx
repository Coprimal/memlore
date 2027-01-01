import { getCurrentWindow } from '@tauri-apps/api/window'
import { Copy, Minus, Square, X } from 'lucide-react'
import type { ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { useWindowMaximized } from '../../hooks/useWindowMaximized'
import { cn } from '../../lib/cn'
import { Button } from '../common/Button'
import { Tooltip } from '../common/Tooltip'

type WindowControlsVariant = 'adwaita' | 'windows'

/**
 * Total width each variant occupies, gaps and padding included. The title
 * bar reserves this much with a spacer so its content never slides under the
 * controls. Keep in sync with `ROW_CLASS` / `SHAPE_CLASS` below.
 */
// eslint-disable-next-line react-refresh/only-export-components -- the width is tied to this file's layout classes; the title bar spacer imports it
export const WINDOW_CONTROLS_WIDTH: Record<WindowControlsVariant, number> = {
  adwaita: 3 * 24 + 2 * 8 + 2 * 8, // 3 × size-6, 2 × gap-2, px-2 on both sides
  windows: 3 * 46, // 3 × w-11.5 (46 px), flush
}

const ROW_CLASS: Record<WindowControlsVariant, string> = {
  // GNOME: round buttons, vertically centred in the bar, with a gap.
  adwaita: 'items-center gap-2 px-2',
  // Windows: flush rectangles in the top-right corner.
  windows: 'items-start',
}

const SHAPE_CLASS: Record<WindowControlsVariant, string> = {
  adwaita: 'size-6 rounded-full',
  windows: 'h-8 w-11.5 rounded-none',
}

function runWindowAction(name: string, action: () => Promise<void>) {
  action().catch((err: unknown) => {
    if (import.meta.env.DEV) console.warn(`[WindowControls] ${name}() rejected:`, err)
  })
}

interface ControlButtonProps {
  kind: 'minimize' | 'maximize' | 'close'
  label: string
  icon: ReactNode
  variant: WindowControlsVariant
  onClick: () => void
}

function ControlButton({ kind, label, icon, variant, onClick }: ControlButtonProps) {
  return (
    <Tooltip content={label} placement="bottom">
      <Button
        variant="ghost"
        size="xs"
        icon={icon}
        aria-label={label}
        onClick={onClick}
        // Stable hook for Snap Layouts on `maximize`: the value never changes
        // with the maximized state. TODO(later): WebView2 keeps the hit test, so
        // hovering shows no flyout; see docs/LATER.md, "Snap Layouts flyout".
        data-window-control={kind}
        // Window controls are OS chrome, not app buttons: dropping
        // `data-variant` (Button spreads props after setting it) keeps the
        // skin-level `button[data-variant]` rules (Clay's ghost slab) from
        // overriding the window-control tokens below.
        data-variant={undefined}
        className={cn(
          'pointer-events-auto text-(--window-control-fg) hover:bg-(--window-control-bg-hover) hover:text-(--window-control-fg)',
          kind === 'close' &&
            'hover:bg-(--window-control-close-bg-hover) hover:text-(--window-control-close-fg-hover)',
          SHAPE_CLASS[variant],
        )}
        // Button's inline transition covers filter/transform only. Reduced
        // motion is handled by the global `transition: none !important` rules.
        style={{ transition: 'background-color var(--motion-fast), color var(--motion-fast)' }}
      />
    </Tooltip>
  )
}

/**
 * Minimize / maximize-restore / close for windows without native decorations
 * (`osTraits.windowChrome === 'custom-controls'`). The caller positions it;
 * its buttons alone take pointer events, so gaps fall through to whatever
 * sits underneath (resize strips, drag region).
 */
export function WindowControls({ variant }: { variant: WindowControlsVariant }) {
  const { t } = useTranslation('nav')
  const maximized = useWindowMaximized()
  const iconClass = 'size-4'

  return (
    <div className={cn('flex h-full justify-end', ROW_CLASS[variant])}>
      <ControlButton
        kind="minimize"
        label={t('titlebar.window_minimize')}
        icon={<Minus className={iconClass} strokeWidth={1.75} />}
        variant={variant}
        onClick={() => runWindowAction('minimize', () => getCurrentWindow().minimize())}
      />
      <ControlButton
        kind="maximize"
        label={t(maximized ? 'titlebar.window_restore' : 'titlebar.window_maximize')}
        icon={
          maximized ? (
            <Copy className={iconClass} strokeWidth={1.75} />
          ) : (
            <Square className={iconClass} strokeWidth={1.75} />
          )
        }
        variant={variant}
        onClick={() => runWindowAction('toggleMaximize', () => getCurrentWindow().toggleMaximize())}
      />
      <ControlButton
        kind="close"
        label={t('titlebar.window_close')}
        icon={<X className={iconClass} strokeWidth={1.75} />}
        variant={variant}
        onClick={() => runWindowAction('close', () => getCurrentWindow().close())}
      />
    </div>
  )
}
