import { describe, expect, it } from 'vitest'
import { chatWindow } from './use-company-chat'

describe('chatWindow', () => {
  it('keeps the newest messages within the endpoint limits', () => {
    const messages = Array.from({ length: 12 }, (_, index) => ({ role: 'user' as const, content: `${index}` }))
    expect(chatWindow(messages).map(message => message.content)).toEqual(['4', '5', '6', '7', '8', '9', '10', '11'])
    const wide = Array.from({ length: 8 }, () => ({ role: 'assistant' as const, content: '€'.repeat(5_000) }))
    const kept = chatWindow(wide)
    expect(kept).toHaveLength(2)
    expect(kept.every(message => message.content.length === 1_000)).toBe(true)
  })
})
