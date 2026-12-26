const DEFAULT_DESTINATION = '/dashboard'

// The destination comes from the address bar, so only same-origin application paths are accepted.
export function safeRedirect(value: unknown): string {
  if (typeof value !== 'string' || !value.startsWith('/')) return DEFAULT_DESTINATION
  try {
    const url = new URL(value, window.location.origin)
    // Dot segments can normalize to a protocol-relative path such as //evil.test.
    if (url.origin !== window.location.origin || url.pathname.startsWith('//') || url.pathname === '/' || url.pathname.startsWith('/auth')) return DEFAULT_DESTINATION
    return `${url.pathname}${url.search}${url.hash}`
  } catch { return DEFAULT_DESTINATION }
}
