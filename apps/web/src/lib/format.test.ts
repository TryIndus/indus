import { describe, expect, it } from 'vitest'
import { currencyCode, money } from './format'

describe('money', () => {
  it('uses two decimals for ordinary prices and the quote currency', () => {
    expect(money(218.27)).toBe('$218.27')
    expect(money(0)).toBe('$0.00')
    expect(money(256.16, 'CAD')).toBe('CA$256.16')
  })

  it('keeps small coin prices readable', () => {
    expect(money(0.5)).toBe('$0.50')
    expect(money(0.04974)).toBe('$0.04974')
    expect(money(0.00000589)).toBe('$0.00000589')
  })

  it('falls back to dollars for missing or malformed currency codes', () => {
    expect(currencyCode('CAD')).toBe('CAD')
    expect(currencyCode('GBp')).toBe('USD')
    expect(currencyCode(null)).toBe('USD')
  })
})
