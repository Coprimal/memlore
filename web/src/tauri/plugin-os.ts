// The web app runs on no desktop OS build: `platform()` answers 'other', and every `isWeb` gate wins.
export function platform(): string {
  return 'other'
}

export function arch(): string {
  return 'other'
}
