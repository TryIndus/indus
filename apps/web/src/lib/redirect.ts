const DEFAULT_DESTINATION = '/dashboard'

// The destination comes from the address bar, so only same-origin application paths are accepted.
export function safeRedirect(value: unknown): string {
  if (typeof value !== 'string' || !value.startsWith('/')) return DEFAULT_DESTINATION
  try {
    const url = new URL(value, window.location.origin)
    if (url.origin !== window.location.origin || url.pathname === '/' || url.pathname.startsWith('/auth')) return DEFAULT_DESTINATION
    return `${url.pathname}${url.search}${url.hash}`
  } catch { return DEFAULT_DESTINATION }
}
