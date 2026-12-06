import { ArrowUpRight, Download, Globe, Laptop, Monitor, Smartphone } from 'lucide-react'
import { latestStableWebVersion } from './changelog/changelogData'
import {
  downloadUrl,
  linuxDownloadUrl,
  linuxDownloadsLive,
  webAppLive,
  webAppUrl,
  windowsDownloadUrl,
  windowsDownloadsLive,
} from './links'
import { msg } from './i18n/messages'

const platformIcons = {
  macOS: Laptop,
  Web: Globe,
  Windows: Monitor,
  Linux: Monitor,
  Android: Smartphone,
  iOS: Smartphone,
} as const

type PlatformName = keyof typeof platformIcons

type PlatformStatus = 'download' | 'open' | 'planned' | 'comingSoon'

/** A desktop OS row: a download link once its launch flag is on, else "Planned" with no link. */
function desktopRow(name: 'Windows' | 'Linux', live: boolean, href: string) {
  return live
    ? { name, status: 'download' as const, href }
    : { name, status: 'planned' as const, href: undefined }
}

const platformItems = [
  { name: 'macOS' as const, status: 'download' as const, href: downloadUrl },
  {
    name: 'Web' as const,
    status: webAppLive ? ('open' as const) : ('comingSoon' as const),
    href: webAppLive ? webAppUrl : undefined,
  },
  desktopRow('Windows', windowsDownloadsLive, windowsDownloadUrl),
  desktopRow('Linux', linuxDownloadsLive, linuxDownloadUrl),
  { name: 'Android' as const, status: 'planned' as const },
  { name: 'iOS' as const, status: 'comingSoon' as const },
] satisfies { name: PlatformName; status: PlatformStatus; href?: string }[]

/** One row per platform, in the landing page's "Platforms" section. */
export function DownloadMatrix() {
  return (
    <div className="platform-list">
      {platformItems.map((item) => {
        const Icon = platformIcons[item.name]
        return (
          <div key={item.name}>
            <Icon className="size-5.5" />
            <span>{item.name === 'Web' ? msg().landing.platforms.web : item.name}</span>
            {item.href ? (
              <strong>
                <a
                  href={item.href}
                  {...(item.status === 'download'
                    ? {
                        target: '_blank',
                        rel: 'noreferrer',
                        'aria-label': msg().landing.platforms.downloadAria,
                      }
                    : {
                        'aria-label': msg().landing.platforms.openAria,
                      })}
                >
                  {item.status === 'download' ? (
                    <>
                      <Download className="size-3.5" /> {msg().landing.platforms[item.status]}
                    </>
                  ) : (
                    <>
                      <Globe className="size-3.5" /> v{latestStableWebVersion}{' '}
                      <ArrowUpRight className="size-3" />
                    </>
                  )}
                </a>
              </strong>
            ) : (
              <small>{item.status !== 'open' && msg().landing.platforms[item.status]}</small>
            )}
          </div>
        )
      })}
    </div>
  )
}
