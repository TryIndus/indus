import type { MarketBars } from './api'
import type { PriceTick } from './market-stream'

export const CHART_RANGES = [
  { value: '1d', label: '1D', intraday: true },
  { value: '5d', label: '5D', intraday: true },
  { value: '1m', label: '1M', intraday: true },
  { value: '6m', label: '6M', intraday: false },
  { value: '1y', label: '1Y', intraday: false },
  { value: '5y', label: '5Y', intraday: false },
] as const
export type ChartRange = (typeof CHART_RANGES)[number]['value']

/** Seconds since the epoch, shifted so that the chart's UTC axis reads as exchange-local time. */
export interface ChartBar { time: number; open: number; high: number; low: number; close: number; volume: number }

const HOUR = 3_600_000
const LIVE_WINDOW_SECONDS = 5 * 60

export function exchangeClock(timezone: string): (milliseconds: number) => number {
  let formatter: Intl.DateTimeFormat
  const options = { hourCycle: 'h23', year: 'numeric', month: 'numeric', day: 'numeric', hour: 'numeric', minute: 'numeric', second: 'numeric' } as const
  try { formatter = new Intl.DateTimeFormat('en-US', { ...options, timeZone: timezone }) }
  catch { formatter = new Intl.DateTimeFormat('en-US', { ...options, timeZone: 'UTC' }) }
  const offsets = new Map<number, number>()
  return milliseconds => {
    const hour = Math.floor(milliseconds / HOUR) * HOUR
    let offset = offsets.get(hour)
    if (offset === undefined) {
      const parts = Object.fromEntries(formatter.formatToParts(hour).map(part => [part.type, Number(part.value)]))
      offset = Date.UTC(parts.year, parts.month - 1, parts.day, parts.hour, parts.minute, parts.second) - hour
      offsets.set(hour, offset)
    }
    return Math.floor((milliseconds + offset) / 1000)
  }
}

/** Joins pages oldest first. The chart requires strictly increasing times, so overlaps are dropped. */
export function chartBars(pages: MarketBars[]): ChartBar[] {
  const result: ChartBar[] = []
  for (const page of pages) {
    const clock = exchangeClock(page.timezone)
    for (const { timestamp, ...prices } of page.bars) {
      const time = clock(Date.parse(timestamp))
      if (time > (result.at(-1)?.time ?? -Infinity)) result.push({ time, ...prices })
    }
  }
  return result
}

/** Folds a live price into the current minute, or returns null when it does not belong to the loaded session. */
export function liveBar(tick: PriceTick, timezone: string, lastLoaded: ChartBar, current: ChartBar): ChartBar | null {
  const seconds = exchangeClock(timezone)(Date.parse(tick.timestamp))
  const minute = seconds - (seconds % 60)
  if (!Number.isFinite(minute) || minute < current.time || minute - lastLoaded.time > LIVE_WINDOW_SECONDS) return null
  if (minute > current.time) return { time: minute, open: tick.price, high: tick.price, low: tick.price, close: tick.price, volume: 0 }
  return { ...current, high: Math.max(current.high, tick.price), low: Math.min(current.low, tick.price), close: tick.price }
}

export function pricePrecision(price: number): number {
  return price > 0 && price < 1 ? Math.min(12, 3 - Math.floor(Math.log10(price))) : 2
}
