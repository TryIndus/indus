import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { AppContextProvider } from '../app-context'
import { ApiError, type ApiClient } from '../lib/api'
import type { AuthAdapter } from '../lib/auth'
import { unavailableMarketStream, type PriceTick } from '../lib/market-stream'
import PriceChart from './PriceChart'

const chart = vi.hoisted(() => {
  const series = () => ({ setData: vi.fn(), update: vi.fn(), applyOptions: vi.fn() })
  return { prices: series(), volumes: series(), fitContent: vi.fn(), setVisible: vi.fn(), remove: vi.fn(), moveCrosshair: (_event: { time?: number }) => {}, changeRange: (_range: { from: number; to: number }) => {} }
})
vi.mock('lightweight-charts', () => ({
  CandlestickSeries: 'candles', HistogramSeries: 'volume', ColorType: { Solid: 'solid' }, CrosshairMode: { Normal: 0 },
  createChart: () => ({
    addSeries: (kind: string) => kind === 'candles' ? chart.prices : chart.volumes,
    priceScale: () => ({ applyOptions: vi.fn() }),
    subscribeCrosshairMove: (listener: typeof chart.moveCrosshair) => { chart.moveCrosshair = listener },
    timeScale: () => ({ fitContent: chart.fitContent, getVisibleLogicalRange: () => ({ from: 0, to: 10 }), setVisibleLogicalRange: chart.setVisible, subscribeVisibleLogicalRangeChange: (listener: typeof chart.changeRange) => { chart.changeRange = listener } }),
    remove: chart.remove,
  }),
}))

const page = (...bars: [string, number][]) => ({ symbol: 'AAPL', currency: 'USD', timezone: 'Europe/London', range: '1d', bars: bars.map(([timestamp, close]) => ({ timestamp, open: close - 1, high: close + 1, low: close - 2, close, volume: 1500 })) })
const latest = page(['2026-12-23T14:30:00Z', 100], ['2026-12-23T14:31:00Z', 110])

function show(resolve: (path: string) => unknown) {
  const get = vi.fn(async (path: string, schema: { parse: (value: unknown) => unknown }) => schema.parse(await resolve(path)))
  const queryClient = new QueryClient({ defaultOptions: { queries: { retryDelay: 0 } } })
  const context = { api: { get } as unknown as ApiClient, auth: {} as AuthAdapter, queryClient, marketStream: unavailableMarketStream }
  const tree = (tick: PriceTick | null) => <AppContextProvider value={context}><QueryClientProvider client={queryClient}><PriceChart symbol="BTC/USD" tick={tick} /></QueryClientProvider></AppContextProvider>
  const view = render(tree(null))
  return { get, tick: (value: PriceTick) => view.rerender(tree(value)), container: view.container }
}
const pan = (container: HTMLElement) => { fireEvent.wheel(container.querySelector('.relative > div')!); act(() => chart.changeRange({ from: 5, to: 50 })) }

describe('PriceChart', () => {
  beforeEach(() => vi.clearAllMocks())

  it('draws the latest bars, reads out the hovered one, and applies live prices', async () => {
    const view = show(() => latest)
    expect(await screen.findByText('$110.00')).toBeVisible()
    expect(screen.queryByText('+10.00%')).not.toBeInTheDocument()
    expect(chart.fitContent).toHaveBeenCalledTimes(1)
    act(() => chart.moveCrosshair({ time: Date.parse('2026-12-23T14:30:00Z') / 1000 }))
    expect(screen.getByText('$100.00')).toBeVisible()
    act(() => chart.moveCrosshair({}))
    view.tick({ symbol: 'BTC/USD', price: 120, timestamp: '2026-12-23T14:31:30Z' })
    expect((await screen.findAllByText('$120.00')).length).toBe(2)
    expect(chart.prices.update).toHaveBeenCalledWith(expect.objectContaining({ high: 120, close: 120 }))
  })

  it('reads out crypto times in the same zone as the live price', async () => {
    const options = Intl.DateTimeFormat().resolvedOptions()
    const zone = vi.spyOn(Intl.DateTimeFormat.prototype, 'resolvedOptions').mockReturnValue({ ...options, timeZone: 'America/Toronto' })
    try {
      show(() => ({ ...latest, timezone: 'UTC' }))
      expect(await screen.findByText('Dec 23, 2026, 9:31 AM EST')).toBeVisible()
    } finally { zone.mockRestore() }
  })

  it('loads older bars only after the person pans, keeps their place, and stops at the start of history', async () => {
    const older = page(['2026-12-22T14:30:00Z', 90], ['2026-12-22T14:31:00Z', 95])
    const view = show(path => {
      if (!path.includes('before=')) return latest
      if (path.includes(encodeURIComponent('2026-12-23T14:30:00Z'))) return older
      throw new ApiError('missing', 404)
    })
    await screen.findByText('$110.00')
    act(() => chart.changeRange({ from: 0, to: 10 }))
    expect(view.get).toHaveBeenCalledTimes(1)
    pan(view.container)
    await waitFor(() => expect(chart.setVisible).toHaveBeenCalledWith({ from: 2, to: 12 }))
    expect(chart.prices.setData.mock.lastCall![0]).toHaveLength(4)
    pan(view.container)
    expect(await screen.findByText('Start of available history')).toBeVisible()
    pan(view.container)
    expect(view.get).toHaveBeenCalledTimes(3)
    expect(view.get.mock.calls[0][0]).toBe('/v1/market/bars/BTC%2FUSD?range=1d')
  })

  it('switches range and zooms from the toolbar', async () => {
    const view = show(path => ({ ...latest, range: path.split('range=')[1] }))
    await screen.findByText('$110.00')
    fireEvent.click(screen.getByRole('button', { name: 'Zoom in' }))
    expect(chart.setVisible).toHaveBeenCalledWith({ from: 4, to: 10 })
    fireEvent.click(screen.getByRole('button', { name: '1Y' }))
    expect(screen.getByRole('button', { name: '1Y' })).toHaveAttribute('aria-pressed', 'true')
    await waitFor(() => expect(view.get).toHaveBeenLastCalledWith('/v1/market/bars/BTC%2FUSD?range=1y', expect.anything(), expect.anything()))
    expect(await screen.findByText('+10.00%')).toBeVisible()
    expect(chart.remove).toHaveBeenCalled()
  })

  it('offers a retry after an outage but not when a range has no prices', async () => {
    let status = 502
    const view = show(() => { throw new ApiError('failed', status) })
    fireEvent.click(await screen.findByRole('button', { name: 'Try again' }))
    status = 404
    expect(await screen.findByText('No prices are available for this range.')).toBeVisible()
    expect(screen.queryByRole('button', { name: 'Try again' })).not.toBeInTheDocument()
    expect(view.get.mock.calls.length).toBeGreaterThan(2)
  })
})
