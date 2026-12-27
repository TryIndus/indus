import { ArrowUp, MessageSquareText } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { MAX_MESSAGE_LENGTH, type useCompanyChat } from '../hooks/use-company-chat'
import { ApiError } from '../lib/api'
import type { Metrics } from '../lib/metrics'

function suggestions(metrics: Metrics): string[] {
  const available = (...keys: string[]) => keys.some(key => typeof metrics[key] === 'number')
  const questions = [
    available('trailing_pe_ratio', 'price_to_sales') && 'What expectations are built into this valuation?',
    available('net_margin', 'operating_margin') && 'What do the margins say about earnings quality?',
    available('revenue_growth') && 'How does growth compare with profitability?',
    available('debt_to_equity', 'current_ratio') && 'Where is the balance-sheet risk?',
  ].filter(question => question !== false)
  return questions.length > 0 ? questions : ['What do today’s price and range show?', 'How far is the price from its 52-week high and low?']
}

export function AskIndus({ symbol, metrics, chat }: { symbol: string; metrics: Metrics; chat: ReturnType<typeof useCompanyChat> }) {
  const [draft, setDraft] = useState('')
  const { messages, ask, retry, pending, error } = chat
  const log = useRef<HTMLDivElement>(null)
  const question = useRef<HTMLParagraphElement>(null)
  // Keep the newest question at the top of the conversation, with its answer below it.
  useEffect(() => {
    if (log.current && question.current) log.current.scrollTop = question.current.offsetTop - log.current.offsetTop
  }, [messages.length, pending])
  const latest = messages.findLastIndex(message => message.role === 'user')
  return <section id="ask-indus" className="card flex scroll-mt-6 flex-col" aria-labelledby="ask-heading">
    <h2 id="ask-heading" className="flex items-center gap-2 font-semibold"><MessageSquareText className="text-primary" size={18} />Ask Indus</h2>
    {messages.length === 0
      ? <div className="mt-4 grid gap-2">{suggestions(metrics).map(question => <button key={question} type="button" onClick={() => ask(question)} className="rounded-xl border border-border px-4 py-3 text-left text-sm hover:border-primary">{question}</button>)}</div>
      : <div ref={log} role="log" aria-label="Conversation" tabIndex={0} className="mt-4 flex max-h-96 flex-col gap-3 overflow-y-auto text-sm leading-6">
        {messages.map((message, index) => <p key={index} ref={index === latest ? question : undefined} className={`whitespace-pre-wrap ${message.role === 'user' ? 'max-w-[85%] self-end rounded-xl bg-secondary px-4 py-2.5' : ''}`}>{message.content}</p>)}
        {pending && <p className="muted animate-pulse">Thinking…</p>}
        {error && <div role="alert"><p>{error instanceof ApiError && error.status === 429 ? 'You have reached the limit for questions. Try again later.' : 'Indus could not answer that.'}</p><button type="button" onClick={retry} className="mt-1 text-xs font-semibold text-primary hover:underline">Try again</button></div>}
      </div>}
    <form className="mt-auto flex gap-2 pt-4" onSubmit={event => { event.preventDefault(); if (pending || !draft.trim()) return; ask(draft); setDraft('') }}>
      <label className="sr-only" htmlFor="ask-input">Ask about {symbol}</label>
      <input id="ask-input" value={draft} onChange={event => setDraft(event.target.value)} maxLength={MAX_MESSAGE_LENGTH} placeholder={`Ask about ${symbol}`} className="w-full rounded-xl border border-input bg-background px-4 py-2.5 text-sm" />
      <button type="submit" disabled={pending} aria-label="Send question" className="ui-button shrink-0 !px-3 disabled:opacity-60"><ArrowUp size={18} /></button>
    </form>
  </section>
}
