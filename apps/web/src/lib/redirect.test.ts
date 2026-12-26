import { describe, expect, it } from 'vitest'
import { safeRedirect } from './redirect'

describe('safeRedirect', () => {
  it('keeps application paths, including encoded symbols', () => {
    expect(safeRedirect('/company/AAPL')).toBe('/company/AAPL')
    expect(safeRedirect('/company/BTC%2FUSD?tab=chart')).toBe('/company/BTC%2FUSD?tab=chart')
  })

  it.each([undefined, 42, '', '/', '/auth', '/auth?redirect=/auth', 'https://evil.test', '//evil.test', '/\\evil.test', '/x/..//evil.test', '/./\\evil.test', 'javascript:alert(1)'])('falls back to the dashboard for %s', value => {
    expect(safeRedirect(value)).toBe('/dashboard')
  })
})
