export function money(value: number, currency = 'USD', options: Intl.NumberFormatOptions = {}): string {
  // Prices below one unit (DOGE, SHIB) need more than two decimals to be distinguishable from zero.
  const magnitude = Math.abs(value)
  const digits = magnitude > 0 && magnitude < 1 ? Math.min(12, 3 - Math.floor(Math.log10(magnitude))) : 2
  return new Intl.NumberFormat('en-US', { style: 'currency', currency, minimumFractionDigits: 2, maximumFractionDigits: digits, ...options }).format(value)
}

export function currencyCode(value: unknown): string {
  return typeof value === 'string' && /^[A-Z]{3}$/.test(value) ? value : 'USD'
}

/** The viewer's local time with its zone, so it cannot be confused with exchange times on the same page. */
export function clockTime(timestamp: string): string {
  return new Date(timestamp).toLocaleTimeString([], { timeZoneName: 'short' })
}
