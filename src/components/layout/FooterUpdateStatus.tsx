import { ArrowDownToLine, RotateCw } from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { useUpdater } from '../../hooks/useUpdater'
import { osTraits, updaterLabelKeys } from '../../lib/platform'
import { ShimmerText } from '../common/ShimmerText'
import { InlineOrb } from '../common/ThinkingOrb'
import { Tooltip } from '../common/Tooltip'

const LABELS = updaterLabelKeys(osTraits.os)

/** Green text pill: the one footer element meant to catch the eye. A plain
 *  `<button>`, not `<Button>`: the skins restyle every `Button` variant (Clay
 *  paints `outline` in the accent colour), and this must stay green. */
const OFFER_CLASS =
  'inline-flex h-6 shrink-0 cursor-pointer items-center gap-1.5 whitespace-nowrap rounded-full border border-success/40 bg-success/10 px-2.5 text-xs font-semibold text-success-text transition-colors duration-(--motion-duration-fast) hover:bg-success/18 motion-safe:active:scale-[0.98]'

/**
 * The updater's footer surface (`useUpdater`): offers a found update, shows
 * the background download, then offers the restart. It stays after "Later"
 * on the modal or the ready card, so a newer version is never just forgotten.
 * Renders nothing when there is no update.
 */
export function FooterUpdateStatus() {
  const { t } = useTranslation('common')
  const { status, progress, pendingUpdate, installedUpdate, installPending, restart } = useUpdater()

  if (status === 'downloading') {
    const percent =
      progress?.total != null && progress.total > 0
        ? Math.min(100, Math.round((progress.downloaded / progress.total) * 100))
        : null
    const label = progress?.done
      ? t(LABELS.finishing)
      : percent != null
        ? t('updater.footer_downloading_percent', { percent })
        : t('updater.footer_downloading')
    return (
      <span
        data-testid="footer-update-progress"
        aria-live="polite"
        className="text-fg-muted inline-flex shrink-0 items-center gap-1.5 whitespace-nowrap"
      >
        <InlineOrb state="searching" aria-hidden />
        <ShimmerText className="text-xs font-medium">{label}</ShimmerText>
      </span>
    )
  }

  if (installedUpdate != null) {
    return (
      <Tooltip
        content={t(LABELS.restartTooltip, { version: installedUpdate.version })}
        placement="top"
        multiline
      >
        <button type="button" className={OFFER_CLASS} onClick={() => void restart()}>
          <RotateCw className="size-3.5" strokeWidth={2} aria-hidden />
          {t('updater.footer_restart')}
        </button>
      </Tooltip>
    )
  }

  if (pendingUpdate != null) {
    return (
      <Tooltip content={t(LABELS.updateTooltip)} placement="top" multiline>
        <button type="button" className={OFFER_CLASS} onClick={() => void installPending()}>
          <ArrowDownToLine className="size-3.5" strokeWidth={2} aria-hidden />
          {t('updater.footer_update', { version: pendingUpdate.version })}
        </button>
      </Tooltip>
    )
  }

  return null
}
