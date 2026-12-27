import { useMutation, useQuery } from '@tanstack/react-query'
import { Link, useParams } from '@tanstack/react-router'
import { MessageSquareText, Sparkles } from 'lucide-react'
import { Suspense, lazy } from 'react'
import { useAppContext } from './app-context'
import { AskIndus } from './components/AskIndus'
import { FavoriteButton } from './components/FavoriteButton'
import { Fundamentals } from './components/Fundamentals'
import { EmptyState, ErrorState, LoadingState, PageHeader } from './components/States'
import { useCompanyChat } from './hooks/use-company-chat'
import { useLivePrice } from './hooks/use-live-price'
import { chatResponseSchema, fundamentalsSchema, isMissing, retryTransient } from './lib/api'
import { pricePrecision } from './lib/chart'
import { currencyCode, money } from './lib/format'
import { buildResearchBrief, numericMetric, type Metrics } from './lib/metrics'

const PriceChart = lazy(() => import('./components/PriceChart'))
const BRIEF_REQUEST = 'Write a concise research brief using the supplied fundamentals. Cover valuation, profitability, cash flow, balance-sheet strength, and the most important risk. Use plain language.'

export function CompanyPage() {
  const { symbol } = useParams({ from: '/_protected/company/$symbol' })
  const normalized = symbol.toUpperCase()
  // The key drops one company's conversation and brief when moving to another.
  return <Company key={normalized} symbol={normalized} />
}

function Company({ symbol }: { symbol: string }) {
  const { api } = useAppContext()
  const fundamentals = useQuery({ queryKey: ['fundamentals', symbol], queryFn: ({ signal }) => api.get(`/v1/fundamentals/${encodeURIComponent(symbol)}`, fundamentalsSchema, signal), retry: retryTransient })
  const chat = useCompanyChat(api, symbol)
  if (fundamentals.isSuccess) {
    const { metrics } = fundamentals.data
    const showChat = () => document.getElementById('ask-indus')?.scrollIntoView({ block: 'center' })
    return <div className="space-y-4">
      <Market symbol={symbol} metrics={metrics} onAsk={() => { showChat(); document.getElementById('ask-input')?.focus({ preventScroll: true }) }} />
      <Fundamentals symbol={symbol} metrics={metrics} onAsk={question => { chat.ask(question); showChat() }} />
      <div className="grid items-start gap-4 lg:grid-cols-2">
        <ResearchBrief symbol={symbol} metrics={metrics} />
        <AskIndus symbol={symbol} metrics={metrics} chat={chat} />
      </div>
    </div>
  }
  return <><PageHeader eyebrow="Company research" title={symbol}>Price, fundamentals, and AI analysis.</PageHeader>
    {fundamentals.isPending ? <LoadingState label="Loading fundamentals" />
      : isMissing(fundamentals.error) ? <EmptyState title={`No data for ${symbol}`} detail="Check the ticker, or search for the company by name."><Link to="/search" className="ui-button mt-4">Search companies</Link></EmptyState>
      : <ErrorState retry={() => fundamentals.refetch()} />}</>
}

/** Owns the live price so that frequent ticks redraw only the header and the chart, from one stream. */
function Market({ symbol, metrics, onAsk }: { symbol: string; metrics: Metrics; onAsk: () => void }) {
  const { tick, status } = useLivePrice(symbol)
  const quoted = numericMetric(metrics.regularMarketPrice)
  const quotedChange = numericMetric(metrics.regularMarketChangePercent)
  const price = tick?.price ?? quoted
  const previousClose = quoted !== undefined && quotedChange !== undefined ? quoted / (1 + quotedChange / 100) : undefined
  const change = price !== undefined && previousClose ? price - previousClose : undefined
  const currency = currencyCode(metrics.currency)
  const name = typeof metrics.shortName === 'string' ? metrics.shortName : symbol
  const about = [name === symbol ? null : symbol, metrics.sector, metrics.industry].filter(item => typeof item === 'string')
  const direction = change !== undefined && change < 0 ? 'text-rose-400' : 'text-emerald-400'
  return <>
    <header className="flex flex-wrap items-end justify-between gap-x-8 gap-y-5 pb-3">
      <div className="min-w-0">
        <h1 className="font-display text-balance text-4xl font-medium leading-none tracking-[-.035em] sm:text-5xl">{name}</h1>
        {about.length > 0 && <p className="muted mt-3 text-sm">{about.join(' · ')}</p>}
        <div className="mt-5 flex flex-wrap items-center gap-2"><FavoriteButton symbol={symbol} /><button type="button" onClick={onAsk} className="ui-button"><MessageSquareText size={16} />Ask Indus</button></div>
      </div>
      <div role="group" aria-label="Latest price" className="sm:text-right">
        <p className="text-4xl font-semibold tracking-tight tabular-nums">{price === undefined ? '—' : money(price, currency)}</p>
        {change !== undefined && previousClose && <p className={`mt-1 text-sm font-semibold tabular-nums ${direction}`}>{change >= 0 ? '+' : '−'}{money(Math.abs(change), currency, { maximumFractionDigits: pricePrecision(previousClose) })} ({change >= 0 ? '+' : '−'}{Math.abs(change / previousClose * 100).toFixed(2)}%)</p>}
        <p className="muted mt-1 text-xs">{tick && status === 'live' ? `Live, updated ${new Date(tick.timestamp).toLocaleTimeString()}` : 'Latest quote'}</p>
      </div>
    </header>
    <Suspense fallback={<div className="card h-[clamp(26rem,64vh,41rem)] animate-pulse" role="status" aria-label="Loading chart" />}><PriceChart symbol={symbol} tick={tick} /></Suspense>
  </>
}

function ResearchBrief({ symbol, metrics }: { symbol: string; metrics: Metrics }) {
  const { api } = useAppContext()
  const brief = useMutation({ mutationFn: () => api.mutate('/v1/chat', 'POST', { symbol, messages: [{ role: 'user', content: BRIEF_REQUEST }] }, chatResponseSchema, crypto.randomUUID()) })
  return <section className="card" aria-labelledby="brief-heading">
    <div className="flex flex-wrap items-center justify-between gap-3">
      <h2 id="brief-heading" className="flex items-center gap-2 font-semibold"><Sparkles className="text-primary" size={18} />Research brief</h2>
      <button type="button" className="ui-button ui-button-outline disabled:opacity-60" disabled={brief.isPending} onClick={() => brief.mutate()}>{brief.isPending ? 'Generating…' : brief.data ? 'Regenerate' : 'Generate brief'}</button>
    </div>
    <p className="mt-4 whitespace-pre-wrap text-sm leading-7">{brief.data?.message.content ?? buildResearchBrief(symbol, metrics)}</p>
    {brief.isError && <p className="mt-3 text-sm text-rose-300" role="alert">The AI brief could not be generated. The summary above comes from the loaded figures.</p>}
  </section>
}
