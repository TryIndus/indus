import { useMutation } from '@tanstack/react-query'
import { useState } from 'react'
import { chatResponseSchema, type ApiClient } from '../lib/api'

export interface ChatMessage { role: 'user' | 'assistant'; content: string }

// The chat endpoint accepts at most 8 messages, 1,000 characters each, and 8,000 bytes together.
const MAX_MESSAGES = 8
export const MAX_MESSAGE_LENGTH = 1_000
const MAX_TOTAL_BYTES = 8_000

export function chatWindow(messages: ChatMessage[]): ChatMessage[] {
  const encoder = new TextEncoder()
  const kept: ChatMessage[] = []
  let bytes = 0
  for (const message of messages.slice(-MAX_MESSAGES).reverse()) {
    const content = message.content.slice(0, MAX_MESSAGE_LENGTH)
    bytes += encoder.encode(content).length
    if (bytes > MAX_TOTAL_BYTES) break
    kept.unshift({ ...message, content })
  }
  return kept
}

export function useCompanyChat(api: ApiClient, symbol: string) {
  const [messages, setMessages] = useState<ChatMessage[]>([])
  const reply = useMutation({
    mutationFn: (history: ChatMessage[]) => api.mutate('/v1/chat', 'POST', { symbol, messages: chatWindow(history) }, chatResponseSchema, crypto.randomUUID()),
    onSuccess: data => setMessages(current => [...current, data.message]),
  })
  const ask = (question: string) => {
    const content = question.trim()
    if (!content || reply.isPending) return
    // A question that never got an answer is replaced, so that failures do not pile up in the history.
    const history: ChatMessage[] = [...(messages.at(-1)?.role === 'user' ? messages.slice(0, -1) : messages), { role: 'user', content }]
    setMessages(history)
    reply.mutate(history)
  }
  return { messages, ask, retry: () => reply.mutate(messages), pending: reply.isPending, error: reply.error }
}
