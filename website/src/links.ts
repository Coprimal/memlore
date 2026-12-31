export const githubUrl = 'https://github.com/Coprimal/memlore'

export const licenseUrl = `${githubUrl}?tab=AGPL-3.0-1-ov-file`

export const editorFeatureRequestUrl = `${githubUrl}/issues/new?title=${encodeURIComponent('Editor feature request: ')}&labels=enhancement`

export const aiFeatureRequestUrl = `${githubUrl}/issues/new?title=${encodeURIComponent('AI feature request: ')}&labels=enhancement`

// The Download button points here, not straight at the .dmg: the Worker at
// dl.memlore.app records the download (time, version, Cloudflare-inferred
// country — never an IP, never a cookie) and then redirects to the GitHub
// asset. If it cannot resolve the current version it falls back to the
// Releases page, so the button degrades rather than dies. See workers/stats/.
export const downloadUrl = 'https://dl.memlore.app/mac'

export const introVideoUrl = 'https://youtu.be/Mv3LZ_P5lwg'

// Privacy-enhanced embed: no cookie until the visitor presses play. Autoplay
// only runs because the iframe mounts after the Watch click.
const introVideoEmbed = (id: string) =>
  `https://www.youtube-nocookie.com/embed/${id}?rel=0&autoplay=1`

export const introVideoEmbedUrl = introVideoEmbed('Mv3LZ_P5lwg')

// The Vietnamese site shows the Vietnamese-language intro.
export const introVideoEmbedUrlVi = introVideoEmbed('sTz3E-IPGKg')

export const webAppUrl = 'https://web.memlore.app'

// Launch flag: deploy-website.yml deploys memlore.app automatically on every push to main.
// This flag MUST stay false until the web companion has been deployed to Cloudflare Pages
// and the read-only smoke test passes (setup-guide.md §5). While false, the marketing site
// displays "Coming soon" without active links to web.memlore.app.
export const webAppLive = true

// Launch flags for the Linux and Windows desktop downloads, like `webAppLive`.
// Each OS plan flips its own flag at its soft launch. While false, the download
// matrix shows that OS as "Planned" with no link, and no page, docs page or
// llms.txt line may claim a download.
export const linuxDownloadsLive = false
export const windowsDownloadsLive = false

// Download routes on the stats Worker (like `downloadUrl` for macOS), one per
// Linux package and architecture: `/linux-*` in workers/stats/src/index.ts.
export const linuxDownloads = [
  { label: 'Linux AppImage (x86_64)', href: 'https://dl.memlore.app/linux-appimage-x64' },
  { label: 'Linux AppImage (arm64)', href: 'https://dl.memlore.app/linux-appimage-arm64' },
  { label: 'Linux .deb (x86_64)', href: 'https://dl.memlore.app/linux-deb-x64' },
  { label: 'Linux .deb (arm64)', href: 'https://dl.memlore.app/linux-deb-arm64' },
]

// Placeholder: the Windows plan adds the Worker route and fills this in before
// flipping its flag.
export const windowsDownloadUrl = 'https://dl.memlore.app/windows'
