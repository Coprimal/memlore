import { ArrowUpRight, Download, Globe, Laptop, Monitor, Smartphone } from 'lucide-react'
import { latestStableWebVersion } from './changelog/changelogData'
import {
  downloadUrl,
  linuxDownloads,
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

type PlatformItem = { name: PlatformName; status: PlatformStatus; href?: string; label?: string }

/** Desktop OS rows: download links once the launch flag is on, else one "Planned" row with no link. */
function desktopRows(
  name: 'Windows' | 'Linux',
  live: boolean,
  downloads: { href: string; label?: string }[],
): PlatformItem[] {
  return live
    ? downloads.map((download) => ({ name, status: 'download', ...download }))
    : [{ name, status: 'planned' }]
}

const platformItems: PlatformItem[] = [
  { name: 'macOS', status: 'download', href: downloadUrl },
  {
    name: 'Web',
    status: webAppLive ? 'open' : 'comingSoon',
    href: webAppLive ? webAppUrl : undefined,
  },
  ...desktopRows('Windows', windowsDownloadsLive, [{ href: windowsDownloadUrl }]),
  ...desktopRows('Linux', linuxDownloadsLive, linuxDownloads),
  { name: 'Android', status: 'planned' },
  { name: 'iOS', status: 'comingSoon' },
]

/** One row per platform (per package on Linux), in the landing page's "Platforms" section. */
export function DownloadMatrix() {
  return (
    <div className="platform-list">
      {platformItems.map((item) => {
        const Icon = platformIcons[item.name]
        return (
          <div key={item.label ?? item.name}>
            <Icon className="size-5.5" />
            <span>
              {item.name === 'Web' ? msg().landing.platforms.web : (item.label ?? item.name)}
            </span>
            {item.href ? (
              <strong>
                <a
                  href={item.href}
                  {...(item.status === 'download'
                    ? {
                        target: '_blank',
                        rel: 'noreferrer',
                        'aria-label': item.label
                          ? `${item.label}: ${msg().landing.platforms.downloadAria}`
                          : msg().landing.platforms.downloadAria,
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

/** Renders `backtick` parts of a message as code. */
function withCode(text: string) {
  return text.split('`').map((part, i) =>
    i % 2 === 1 ? (
      <code key={i} style={{ fontFamily: 'var(--font-mono)', overflowWrap: 'anywhere' }}>
        {part}
      </code>
    ) : (
      part
    ),
  )
}

const linuxSteps = ['appimage', 'deb', 'ai', 'heic', 'video', 'keyring'] as const

/** Linux requirements and install steps, below the matrix. Only rendered while `linuxDownloadsLive`. */
export function LinuxInstall() {
  const linux = msg().landing.platforms.linux
  return (
    <section className="platform-section">
      <div>
        <h2>{linux.title}</h2>
        <p>{withCode(linux.text)}</p>
      </div>
      {/* The matrix gives its first three rows equal heights; these rows fit their text. */}
      <div className="platform-list" style={{ gridTemplateRows: 'none' }}>
        {linuxSteps.map((step) => (
          <div key={step}>
            <span style={{ minWidth: 0 }}>{withCode(linux[step])}</span>
          </div>
        ))}
      </div>
    </section>
  )
}
