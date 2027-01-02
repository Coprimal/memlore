/** `ref` of an error at the end of a dialog that scrolls: without it the error can
 *  appear below the visible part, next to a button that seems to do nothing. */
export function scrollToAlert(alert: HTMLElement | null): void {
  alert?.scrollIntoView({ block: 'nearest' })
}
