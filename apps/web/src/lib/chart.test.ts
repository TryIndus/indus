import { describe, expect, it } from 'vitest'
import { chartBars, exchangeClock, liveBar, pricePrecision } from './chart'

const bar = (timestamp: string, close = 1) => ({ timestamp, open: close, high: close, low: close, close, volume: 1 })
const page = (bars: ReturnType<typeof bar>[]) => ({ symbol: 'AAPL', currency: 'USD', timezone: 'America/New_York', range: '1d' as const, bars })
const at = (value: string) => Date.parse(value) / 1000

describe('chart data', () => {
  it('reads times on the exchange clock across daylight saving and falls back to UTC', () => {
    const clock = exchangeClock('America/New_York')
    expect(clock(Date.parse('2026-12-23T14:30:00Z'))).toBe(at('2026-12-23T09:30:00Z'))
    expect(clock(Date.parse('2026-07-01T13:30:00Z'))).toBe(at('2026-07-01T09:30:00Z'))
    expect(exchangeClock('Not/AZone')(Date.parse('2026-07-01T13:30:00Z'))).toBe(at('2026-07-01T13:30:00Z'))
  })

  it('joins older pages and drops overlapping bars', () => {
    const bars = chartBars([page([bar('2026-12-22T14:30:00Z', 1), bar('2026-12-23T14:30:00Z', 2)]), page([bar('2026-12-23T14:30:00Z', 9), bar('2026-12-23T14:31:00Z', 3)])])
    expect(bars.map(item => item.close)).toEqual([1, 2, 3])
  })

  it('folds live prices into the current minute and ignores ones outside the session', () => {
    const [last] = chartBars([page([bar('2026-12-23T14:30:00Z', 10)])])
    const tick = (timestamp: string, price: number) => liveBar({ symbol: 'AAPL', price, timestamp }, 'America/New_York', last, last)
    expect(tick('2026-12-23T14:30:40Z', 12)).toMatchObject({ time: last.time, open: 10, high: 12, low: 10, close: 12, volume: 1 })
    expect(tick('2026-12-23T14:31:10Z', 9)).toMatchObject({ time: last.time + 60, open: 9, close: 9, volume: 0 })
    expect(tick('2026-12-23T14:29:00Z', 9)).toBeNull()
    expect(tick('2026-12-23T18:00:00Z', 9)).toBeNull()
  })

  it('keeps enough decimals for coins below one unit', () => {
    expect([pricePrecision(342.4), pricePrecision(0.1234), pricePrecision(0.00001234)]).toEqual([2, 4, 8])
  })
})
