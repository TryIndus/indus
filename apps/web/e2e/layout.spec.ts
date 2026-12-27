import { expect, type Page, test } from '@playwright/test'

// Layout and loading behavior that unit tests cannot see. The API is stubbed, so no other service is needed.
const now = '2026-09-01T14:30:00.000Z'
const longAnswer = Array.from({ length: 30 }, (_, index) => `Paragraph ${index + 1} of the answer.`).join('\n\n')

async function openCompany(page: Page) {
  await page.addInitScript(() => localStorage.setItem('indus:e2e-auth', 'true'))
  await page.route(/\/v1\//, route => {
    const path = new URL(route.request().url()).pathname
    const headers = { 'access-control-allow-origin': '*', 'access-control-allow-headers': '*', 'access-control-allow-methods': '*' }
    if (route.request().method() === 'OPTIONS') return route.fulfill({ status: 204, headers })
    const json = path.startsWith('/v1/fundamentals/') ? { symbol: 'AAPL', as_of: now, source: 'test', metrics: { regularMarketPrice: 200, market_cap: 1e12, net_margin: 0.25, trailing_pe_ratio: 30 } }
      : path.startsWith('/v1/market/bars/') ? { symbol: 'AAPL', currency: 'USD', timezone: 'America/New_York', range: '1d', bars: [{ timestamp: now, open: 198, high: 201, low: 197, close: 200, volume: 900 }] }
        : path === '/v1/chat' ? { conversation_id: '00000000-0000-4000-8000-000000000010', message: { role: 'assistant', content: longAnswer }, sources: [], usage: { input_tokens: 1, output_tokens: 1 } }
          : { next_cursor: null, items: [] }
    return route.fulfill({ headers, json })
  })
  await page.goto('/company/AAPL')
  await expect(page.getByRole('heading', { name: 'AAPL', level: 1 })).toBeVisible()
}

test('shows a loading message instead of a blank page until the app starts', async ({ page }) => {
  let release = () => {}
  const held = new Promise<void>(resolve => { release = resolve })
  await page.route('**/assets/*.js', async route => { await held; await route.continue() })
  await page.goto('/privacy', { waitUntil: 'commit' })
  const loading = () => page.evaluate(() => {
    const root = document.getElementById('root')
    if (!root) return null
    const style = getComputedStyle(root, '::before')
    return { content: style.content, opacity: style.opacity }
  })
  await expect.poll(loading).toEqual({ content: '"Loading Indus..."', opacity: '1' })
  release()
  await expect(page.getByRole('heading', { name: 'Privacy policy' })).toBeVisible()
  expect((await loading())?.content).toBe('none')
})

test('keeps the menu and top bar in place while a long page scrolls', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 600 })
  await openCompany(page)
  await page.evaluate(() => window.scrollTo({ top: document.body.scrollHeight, behavior: 'instant' }))
  expect(await page.evaluate(() => window.scrollY)).toBeGreaterThan(100)
  await expect(page.getByRole('link', { name: 'Dashboard' })).toBeInViewport({ ratio: 1 })
  await expect(page.getByText('Financial intelligence', { exact: true })).toBeInViewport({ ratio: 1 })
})

test('moves the conversation to the newest question', async ({ page }) => {
  await openCompany(page)
  for (const question of ['First question?', 'Second question?']) {
    await page.getByLabel('Ask about AAPL').fill(question)
    await page.getByRole('button', { name: 'Send question' }).click()
    await expect(page.getByText('Thinking…')).toBeHidden()
    await expect(page.getByRole('log').getByText('Paragraph 30 of the answer.').last()).toBeAttached()
  }
  await expect(page.getByText('Second question?')).toBeInViewport()
  await expect(page.getByText('First question?')).not.toBeInViewport()
})
