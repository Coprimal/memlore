// The mockup harness and the website demo always look like the macOS app, whatever the visitor's OS.
export function platform(): string {
  return 'macos'
}

export function arch(): string {
  return 'aarch64'
}
