import { useQuery } from '@tanstack/react-query'
import { CandlestickSeries, ColorType, CrosshairMode, HistogramSeries, createChart, type IChartApi, type ISeriesApi, type UTCTimestamp } from 'lightweight-charts'
import { Maximize2, ZoomIn, ZoomOut } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useAppContext } from '../app-context'
import { isMissing, marketBarsSchema, retryTransient, type MarketBars } from '../lib/api'
import { CHART_RANGES, chartBars, liveBar, pricePrecision, type ChartBar, type ChartRange } from '../lib/chart'
import { money } from '../lib/format'
import type { PriceTick } from '../lib/market-stream'

// The chart draws on a canvas, which cannot read the page's CSS variables.
const colors = { up: '#34d399', down: '#fb7185', upVolume: 'rgba(52,211,153,.25)', downVolume: 'rgba(251,113,133,.22)', text: '#93a18f', grid: 'rgba(208,225,213,.06)', border: 'rgba(208,225,213,.15)', crosshair: 'rgba(208,225,213,.4)', label: '#2c3a30' }
const LOAD_OLDER_WITHIN_BARS = 20

const candle = ({ time, open, high, low, close }: ChartBar) => ({ time: time as UTCTimestamp, open, high, low, close })
const volume = (bar: ChartBar) => ({ time: bar.time as UTCTimestamp, value: bar.volume, color: bar.close >= bar.open ? colors.upVolume : colors.downVolume })

export default function PriceChart({ symbol, tick }: { symbol: string; tick: PriceTick | null }) {
  const [range, setRange] = useState<ChartRange>('1d')
  return <section className="card !p-0 overflow-hidden" aria-label={`${symbol} price chart`}>
    <ChartView key={range} symbol={symbol} range={range} tick={range === '1d' ? tick : null} onRange={setRange} />
  </section>
}

function ChartView({ symbol, range, tick, onRange }: { symbol: string; range: ChartRange; tick: PriceTick | null; onRange: (range: ChartRange) => void }) {
  const { api } = useAppContext()
  const path = `/v1/market/bars/${encodeURIComponent(symbol)}?range=${range}`
  const latest = useQuery({
    queryKey: ['market-bars', symbol, range],
    queryFn: ({ signal }) => api.get(path, marketBarsSchema, signal),
    retry: retryTransient,
    refetchInterval: range === '1d' ? 60_000 : false,
  })
  const [older, setOlder] = useState<MarketBars[]>([])
  const [olderStatus, setOlderStatus] = useState<'idle' | 'loading' | 'done'>('idle')
  const [hovered, setHovered] = useState<ChartBar | null>(null)
  const [live, setLive] = useState<ChartBar | null>(null)
  const container = useRef<HTMLDivElement>(null)
  const chart = useRef<{ api: IChartApi; prices: ISeriesApi<'Candlestick'>; volumes: ISeriesApi<'Histogram'> } | null>(null)
  const drawn = useRef<ChartBar[]>([])
  const moved = useRef(false)
  const loadOlder = useRef<() => void>(() => undefined)

  const bars = useMemo(() => latest.data ? chartBars([...older, latest.data]) : [], [older, latest.data])
  const intraday = CHART_RANGES.some(item => item.value === range && item.intraday)

  useEffect(() => {
    loadOlder.current = () => {
      const first = older[0]?.bars[0] ?? latest.data?.bars[0]
      if (!first || olderStatus !== 'idle') return
      setOlderStatus('loading')
      api.get(`${path}&before=${encodeURIComponent(first.timestamp)}`, marketBarsSchema).then(
        page => { setOlder(pages => [page, ...pages]); setOlderStatus('idle') },
        // Any other failure keeps the chart usable; the next pan tries again.
        (error: unknown) => setOlderStatus(isMissing(error) ? 'done' : 'idle'),
      )
    }
  }, [api, latest.data, older, olderStatus, path])

  useEffect(() => {
    const element = container.current
    if (!element) return
    const instance = createChart(element, {
      autoSize: true,
      layout: { background: { type: ColorType.Solid, color: 'transparent' }, textColor: colors.text, fontSize: 11 },
      grid: { vertLines: { color: colors.grid }, horzLines: { color: colors.grid } },
      crosshair: { mode: CrosshairMode.Normal, vertLine: { color: colors.crosshair, labelBackgroundColor: colors.label }, horzLine: { color: colors.crosshair, labelBackgroundColor: colors.label } },
      rightPriceScale: { borderColor: colors.border, scaleMargins: { top: 0.08, bottom: 0.24 } },
      timeScale: { borderColor: colors.border, timeVisible: intraday, secondsVisible: false, rightOffset: 4, minBarSpacing: 0.3 },
      handleScroll: { vertTouchDrag: false },
    })
    const prices = instance.addSeries(CandlestickSeries, { upColor: colors.up, downColor: colors.down, wickUpColor: colors.up, wickDownColor: colors.down, borderVisible: false })
    const volumes = instance.addSeries(HistogramSeries, { priceFormat: { type: 'volume' }, priceScaleId: 'volume', lastValueVisible: false, priceLineVisible: false })
    instance.priceScale('volume').applyOptions({ scaleMargins: { top: 0.82, bottom: 0 } })
    chart.current = { api: instance, prices, volumes }

    instance.subscribeCrosshairMove(event => setHovered(event.time === undefined ? null : drawn.current.find(bar => bar.time === event.time) ?? null))
    instance.timeScale().subscribeVisibleLogicalRangeChange(visible => {
      // Fitting the first page also touches its left edge, so only a person's own pan or zoom loads more.
      if (visible && moved.current && visible.from < LOAD_OLDER_WITHIN_BARS) loadOlder.current()
    })
    const markMoved = () => { moved.current = true }
    const gestures = ['pointerdown', 'touchstart', 'wheel'] as const
    for (const gesture of gestures) element.addEventListener(gesture, markMoved, { capture: true, passive: true })
    return () => {
      for (const gesture of gestures) element.removeEventListener(gesture, markMoved, { capture: true })
      instance.remove()
      chart.current = null
      drawn.current = []
    }
  }, [intraday])

  useEffect(() => {
    const current = chart.current
    if (!current || bars.length === 0) return
    const previousFirst = drawn.current[0]
    const scale = current.api.timeScale()
    const visible = scale.getVisibleLogicalRange()
    const precision = pricePrecision(bars.at(-1)!.close)
    current.prices.applyOptions({ priceFormat: { type: 'price', precision, minMove: 10 ** -precision } })
    current.prices.setData(bars.map(candle))
    current.volumes.setData(bars.map(volume))
    drawn.current = bars
    setLive(null)
    if (!previousFirst) { scale.fitContent(); return }
    const added = bars.findIndex(bar => bar.time >= previousFirst.time)
    if (added > 0 && visible) scale.setVisibleLogicalRange({ from: visible.from + added, to: visible.to + added })
  }, [bars])

  const timezone = latest.data?.timezone
  useEffect(() => {
    const current = chart.current
    const last = drawn.current.at(-1)
    const lastLoaded = bars.at(-1)
    if (!current || !tick || !timezone || !last || !lastLoaded) return
    const next = liveBar(tick, timezone, lastLoaded, last)
    if (!next) return
    current.prices.update(candle(next))
    current.volumes.update(volume(next))
    drawn.current = next.time === last.time ? [...drawn.current.slice(0, -1), next] : [...drawn.current, next]
    setLive(next)
  }, [bars, tick, timezone])

  const zoom = useCallback((factor: number) => {
    const scale = chart.current?.api.timeScale()
    const visible = scale?.getVisibleLogicalRange()
    if (!scale || !visible) return
    moved.current = true
    scale.setVisibleLogicalRange({ from: visible.to - (visible.to - visible.from) * factor, to: visible.to })
  }, [])

  const newest = live ?? bars.at(-1)
  const shown = hovered ?? newest
  const currency = latest.data?.currency
  const baseline = latest.data?.bars[0].close
  // The page header already shows the day's change, which is measured from the previous close.
  const change = range !== '1d' && newest && baseline ? (newest.close / baseline - 1) * 100 : undefined

  return <>
    <div className="flex flex-wrap items-center justify-between gap-3 border-b border-border px-4 py-3 sm:px-5">
      <div role="group" aria-label="Chart range" className="flex gap-1">
        {CHART_RANGES.map(item => <button key={item.value} type="button" aria-pressed={range === item.value} onClick={() => onRange(item.value)} className={`rounded-lg px-3 py-1.5 text-xs font-semibold ${range === item.value ? 'bg-primary text-primary-foreground' : 'text-muted-foreground hover:bg-secondary hover:text-foreground'}`}>{item.label}</button>)}
      </div>
      <div className="flex items-center gap-1">
        {change !== undefined && <span className={`mr-2 text-sm font-semibold tabular-nums ${change >= 0 ? 'text-emerald-400' : 'text-rose-400'}`}>{change >= 0 ? '+' : ''}{change.toFixed(2)}% <span className="muted font-normal">{range.toUpperCase()}</span></span>}
        <ChartButton label="Zoom in" onClick={() => zoom(0.6)}><ZoomIn size={16} /></ChartButton>
        <ChartButton label="Zoom out" onClick={() => zoom(1.6)}><ZoomOut size={16} /></ChartButton>
        <ChartButton label="Reset view" onClick={() => chart.current?.api.timeScale().fitContent()}><Maximize2 size={16} /></ChartButton>
      </div>
    </div>
    <dl className="flex min-h-9 flex-wrap items-center gap-x-4 gap-y-1 px-4 pt-3 text-xs tabular-nums sm:px-5">
      {shown && <>
        <div><dt className="sr-only">Time</dt><dd className="muted">{barTime(shown.time, intraday)}</dd></div>
        {([['O', 'Open', shown.open], ['H', 'High', shown.high], ['L', 'Low', shown.low], ['C', 'Close', shown.close]] as const).map(([short, name, value]) => <div key={name} className="flex gap-1.5"><dt className="muted"><abbr title={name} className="no-underline">{short}</abbr></dt><dd>{money(value, currency)}</dd></div>)}
        <div className="flex gap-1.5"><dt className="muted"><abbr title="Volume" className="no-underline">Vol</abbr></dt><dd>{new Intl.NumberFormat('en-US', { notation: 'compact', maximumFractionDigits: 1 }).format(shown.volume)}</dd></div>
      </>}
    </dl>
    <div className="relative px-2 pb-2">
      <div ref={container} className="h-[clamp(20rem,52vh,34rem)] w-full" />
      {latest.isPending && <div role="status" className="muted absolute inset-0 grid place-items-center text-sm">Loading chart…</div>}
      {latest.isError && bars.length === 0 && <div role="alert" className="absolute inset-0 grid place-content-center justify-items-center gap-3 text-sm"><p>{isMissing(latest.error) ? 'No prices are available for this range.' : 'The chart could not be loaded.'}</p>{!isMissing(latest.error) && <button type="button" className="ui-button ui-button-outline" onClick={() => latest.refetch()}>Try again</button>}</div>}
      {olderStatus !== 'idle' && <p role="status" className="muted pointer-events-none absolute left-5 top-2 rounded-lg border border-border bg-card px-2.5 py-1 text-xs">{olderStatus === 'loading' ? 'Loading older prices…' : 'Start of available history'}</p>}
    </div>
  </>
}

function ChartButton({ label, onClick, children }: { label: string; onClick: () => void; children: React.ReactNode }) {
  return <button type="button" aria-label={label} title={label} onClick={onClick} className="grid size-8 place-items-center rounded-lg text-muted-foreground hover:bg-secondary hover:text-foreground">{children}</button>
}

function barTime(time: number, intraday: boolean): string {
  return new Date(time * 1000).toLocaleString('en-US', { timeZone: 'UTC', year: 'numeric', month: 'short', day: 'numeric', ...(intraday ? { hour: 'numeric', minute: '2-digit' } : {}) })
}
