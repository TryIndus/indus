import { useQueries } from '@tanstack/react-query'
import { Sparkles } from 'lucide-react'
import { useCallback, useEffect, useRef, useState, type CSSProperties, type ReactNode } from 'react'
import { useAppContext } from '../app-context'
import { ApiError, explanationsSchema, type MetricInsight } from '../lib/api'
import { metricDefinitions, metricGroups, metricLabel, metricValue, type Metrics } from '../lib/metrics'

const INSIGHTS_PER_REQUEST = 20
const HOVER_DELAY = 120
const CARD_WIDTH = 320
const signals = {
  positive: { label: 'Positive', dot: 'bg-emerald-400', text: 'text-emerald-400' },
  caution: { label: 'Caution', dot: 'bg-amber-300', text: 'text-amber-300' },
  negative: { label: 'Negative', dot: 'bg-rose-400', text: 'text-rose-400' },
  neutral: { label: 'Neutral', dot: 'bg-muted-foreground', text: 'text-muted-foreground' },
} as const

interface InsightState { insight?: MetricInsight; pending: boolean; error: unknown; request: () => void }

/** Insights are requested on first interest, many metrics at a time, because each request spends AI quota. */
function useInsights(symbol: string, keys: string[]): (key: string) => InsightState {
  const { api } = useAppContext()
  const [requested, setRequested] = useState<ReadonlySet<number>>(new Set())
  const batches = Array.from({ length: Math.ceil(keys.length / INSIGHTS_PER_REQUEST) }, (_, index) => keys.slice(index * INSIGHTS_PER_REQUEST, (index + 1) * INSIGHTS_PER_REQUEST))
  const results = useQueries({ queries: batches.map((metrics, index) => ({
    queryKey: ['insights', symbol, metrics],
    queryFn: ({ signal }: { signal: AbortSignal }) => api.mutate('/v1/explanations', 'POST', { symbol, metrics }, explanationsSchema, crypto.randomUUID(), signal),
    enabled: requested.has(index), retry: false, staleTime: 15 * 60_000, refetchOnWindowFocus: false, refetchOnReconnect: false,
  })) })
  return key => {
    const index = Math.floor(keys.indexOf(key) / INSIGHTS_PER_REQUEST)
    const result = results[index]
    return {
      insight: result?.data?.explanations.find(item => item.metric === key),
      pending: result?.isFetching ?? false,
      error: result?.error,
      request: () => { if (result?.isError) void result.refetch(); else setRequested(current => current.has(index) ? current : new Set(current).add(index)) },
    }
  }
}

export function Fundamentals({ symbol, metrics, onAsk }: { symbol: string; metrics: Metrics; onAsk: (question: string) => void }) {
  const groups = metricGroups(metrics)
  const numeric = groups.flatMap(group => group.keys).filter(key => typeof metrics[key] === 'number')
  const insightFor = useInsights(symbol, numeric)
  return <section className="card" aria-labelledby="fundamentals-heading">
    <div className="flex flex-wrap items-baseline justify-between gap-2">
      <h2 id="fundamentals-heading" className="font-semibold">Fundamentals</h2>
      {numeric.length > 0 && <p className="muted flex items-center gap-1.5 text-xs"><Sparkles size={13} className="text-primary" />Select a number for an AI insight, or a name for what it means.</p>}
    </div>
    {groups.length === 0 ? <p className="muted mt-4 text-sm">No fundamentals have been published for this instrument.</p>
      : <div className={`mt-5 gap-x-10 ${groups.length > 1 ? 'sm:columns-2 xl:columns-3' : ''}`}>{groups.map(group => <div key={group.title} className="mb-6 break-inside-avoid">
        <h3 className="border-b border-border pb-2 text-sm font-semibold">{group.title}</h3>
        <dl className={groups.length > 1 ? '' : 'grid gap-x-10 sm:grid-cols-2 xl:grid-cols-3'}>{group.keys.map(key => {
          const label = metricLabel(key); const value = metricValue(key, metrics[key], metrics); const definition = metricDefinitions[key]
          return <div key={key} className="flex items-baseline justify-between gap-4 border-b border-border/50 py-2 text-sm">
            <dt className="muted">{definition ? <HoverCard label={`What ${label} means`} trigger={label}><p className="font-semibold">{label}</p><p className="muted mt-1.5 leading-6">{definition}</p></HoverCard> : label}</dt>
            <dd className="text-right font-medium tabular-nums">{typeof metrics[key] === 'number'
              ? <MetricInsightCard label={label} value={value} state={insightFor(key)} onAsk={() => onAsk(`What does ${label} of ${value} tell me about ${symbol}, and what should I check next?`)} />
              : value}</dd>
          </div>
        })}</dl>
      </div>)}</div>}
  </section>
}

function MetricInsightCard({ label, value, state, onAsk }: { label: string; value: string; state: InsightState; onAsk: () => void }) {
  const { insight, pending, error, request } = state
  const signal = insight && signals[insight.signal]
  const trigger = <>{signal && <span aria-hidden="true" className={`mr-2 inline-block size-1.5 rounded-full align-middle ${signal.dot}`} />}{value}</>
  return <HoverCard label={`AI insight: ${label} ${value}`} trigger={trigger} onOpen={() => { if (!insight && !pending && !error) request() }}>
    <div className="flex items-baseline justify-between gap-3"><p className="font-semibold">{label} <span className="muted font-normal">{value}</span></p>{signal && <span className={`text-xs font-semibold ${signal.text}`}>{signal.label}</span>}</div>
    <div className="mt-1.5 leading-6" aria-live="polite">
      {insight ? <p>{insight.explanation}</p>
        : pending ? <p className="muted animate-pulse">Reading the fundamentals…</p>
        : error || !insight ? <p>{error instanceof ApiError && error.status === 429 ? 'You have reached the limit for AI insights. Try again later.' : 'This insight could not be generated.'}</p> : null}
    </div>
    {insight ? <button type="button" onClick={onAsk} className="mt-3 text-xs font-semibold text-primary hover:underline">Ask a follow-up</button>
      : !pending && <button type="button" onClick={request} className="mt-3 text-xs font-semibold text-primary hover:underline">Try again</button>}
  </HoverCard>
}

/** Opens on hover, focus, or tap. The card stays inside the trigger's element so keyboard focus can move into it. */
function HoverCard({ label, trigger, onOpen, children }: { label: string; trigger: ReactNode; onOpen?: () => void; children: ReactNode }) {
  const [position, setPosition] = useState<CSSProperties | null>(null)
  const button = useRef<HTMLButtonElement>(null)
  const wrapper = useRef<HTMLDivElement>(null)
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined)
  const close = useCallback(() => { clearTimeout(timer.current); setPosition(null) }, [])
  // Focusing or clicking a metric can scroll it into view, so an open card follows its trigger instead of closing.
  const place = useCallback(() => {
    const box = button.current?.getBoundingClientRect()
    if (!box) return
    const width = Math.min(CARD_WIDTH, window.innerWidth - 24)
    const left = Math.max(12, Math.min(box.left + box.width / 2 - width / 2, window.innerWidth - width - 12))
    setPosition({ left, width, ...(box.bottom > window.innerHeight * 0.6 ? { bottom: window.innerHeight - box.top } : { top: box.bottom }) })
  }, [])
  const open = () => {
    clearTimeout(timer.current)
    if (position) return
    place()
    onOpen?.()
  }
  const isOpen = position !== null
  useEffect(() => () => clearTimeout(timer.current), [])
  useEffect(() => {
    if (!isOpen) return
    const onKey = (event: KeyboardEvent) => { if (event.key === 'Escape') close() }
    const onPress = (event: PointerEvent) => { if (!wrapper.current?.contains(event.target as Node)) close() }
    window.addEventListener('scroll', place, { passive: true })
    window.addEventListener('keydown', onKey)
    window.addEventListener('pointerdown', onPress)
    return () => { window.removeEventListener('scroll', place); window.removeEventListener('keydown', onKey); window.removeEventListener('pointerdown', onPress) }
  }, [close, isOpen, place])
  return <div ref={wrapper} className="inline-block" onMouseEnter={() => { timer.current = setTimeout(open, HOVER_DELAY) }} onMouseLeave={close} onBlur={event => { if (!event.currentTarget.contains(event.relatedTarget)) close() }}>
    <button ref={button} type="button" aria-label={label} aria-expanded={isOpen} onClick={open} onFocus={open} className="cursor-help text-inherit underline decoration-border decoration-dotted decoration-2 underline-offset-4 hover:decoration-primary">{trigger}</button>
    {position && <div role="dialog" aria-label={label} style={position} className="fixed z-50 py-2 text-left font-normal"><div className="rounded-xl border border-border bg-card p-4 text-sm text-foreground shadow-2xl">{children}</div></div>}
  </div>
}
