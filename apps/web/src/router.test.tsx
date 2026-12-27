import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory } from '@tanstack/react-router'
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { AppContextProvider } from './app-context'
import type { AppContext } from './lib/context'
import { ApiError } from './lib/api'
import { unavailableMarketStream } from './lib/market-stream'
import { makeRouter } from './router'
import type { AuthAdapter } from './lib/auth'

const now = '2026-08-05T12:00:00.000Z'
const barsResponse = { symbol: 'AAPL', currency: 'USD', timezone: 'America/New_York', range: '1d', bars: [{ timestamp: now, open: 217, high: 219, low: 216, close: 218.27, volume: 1200 }] }
vi.mock('./components/PriceChart', () => ({ default: ({ symbol }: { symbol: string }) => <div role="img" aria-label={`${symbol} chart`} /> }))
afterEach(() => { sessionStorage.clear(); vi.restoreAllMocks() })
function responseFor(path: string): unknown {
  if (path === '/v1/market/summary') return { indices: [], watchlist: [] }
  if (path.startsWith('/v1/market/bars/')) return barsResponse
  if (path.startsWith('/v1/fundamentals/')) return { symbol: 'AAPL', as_of: now, source: 'Yahoo Finance', metrics: { regularMarketPrice: 218.27, market_cap: 3_200_000_000_000, net_margin: 0.25 } }
  if (path === '/v1/me') return { id: '00000000-0000-4000-8000-000000000001', email: 'user@example.test', display_name: 'Avery Investor', created_at: now, updated_at: now }
  return { next_cursor: null, items: [] }
}

function context(authenticated: boolean, resolve: (path: string) => unknown | Promise<unknown> = responseFor, mutate: (path: string, method: string, body: unknown, idempotencyKey: string) => unknown | Promise<unknown> = (_path, _method, body) => body): AppContext {
  let authState = authenticated
  return {
    auth: {
      googleSignInAvailable: false,
      startGoogleSignIn: vi.fn(async () => {}),
      completeGoogleSignIn: vi.fn(async () => { authState = true; return '/dashboard' }),
      getUser: vi.fn(async () => authState ? { id: 'user-1', email: 'user@example.test' } : null),
      signOut: vi.fn(async () => { authState = false; return false }),
      accessToken: vi.fn(async () => null),
      passwordSignIn: vi.fn(async () => { authState = true }),
      signUp: vi.fn(async () => 'confirmation-required' as const),
      confirmSignUp: vi.fn(async () => {}),
      resendConfirmationCode: vi.fn(async () => {}),
      requestPasswordReset: vi.fn(async () => {}),
      confirmPasswordReset: vi.fn(async () => {}),
    },
    api: {
      get: async (path, schema) => schema.parse(await resolve(path)),
      mutate: async (path, method, body, schema, idempotencyKey) => schema.parse(await mutate(path, method, body, idempotencyKey)),
    },
    queryClient: new QueryClient({ defaultOptions: { queries: { retry: false, retryDelay: 0 } } }),
    marketStream: unavailableMarketStream,
  }
}

async function renderPath(path: string, authenticated: boolean, resolve?: (path: string) => unknown | Promise<unknown>, mutate?: (path: string, method: string, body: unknown, idempotencyKey: string) => unknown | Promise<unknown>, authOverrides?: Partial<AuthAdapter>) {
  const value = context(authenticated, resolve, mutate)
  Object.assign(value.auth, authOverrides)
  const router = makeRouter(value, createMemoryHistory({ initialEntries: [path] }))
  render(<AppContextProvider value={value}><QueryClientProvider client={value.queryClient}><RouterProvider router={router} /></QueryClientProvider></AppContextProvider>)
  await waitFor(() => expect(router.state.status).toBe('idle'))
  return router
}

describe('application routing', () => {
  it('renders the PR 17 public landing experience', async () => {
    await renderPath('/', false)
    expect(await screen.findByRole('heading', { name: 'Financial intelligence, in context.' })).toBeVisible()
    expect(screen.getByRole('link', { name: 'Start researching' })).toHaveAttribute('href', '/auth')
    expect(screen.getByRole('heading', { name: 'Research a company without switching tools.' })).toBeVisible()
  })

  it('publishes the privacy policy and links it from the home and sign-in pages', async () => {
    for (const path of ['/', '/auth']) {
      await renderPath(path, false)
      expect(await screen.findByRole('link', { name: 'Privacy policy' })).toHaveAttribute('href', '/privacy')
      cleanup()
    }
    await renderPath('/privacy', false)
    expect(await screen.findByRole('heading', { name: 'Privacy policy' })).toBeVisible()
    expect(screen.getByRole('heading', { name: 'If you sign in with Google' })).toBeVisible()
    expect(document.title).toBe('Privacy policy · Indus')
  })

  it('redirects an anonymous user away from protected pages', async () => {
    const router = await renderPath('/reports', false)
    await waitFor(() => expect(router.state.location.pathname).toBe('/auth'))
    expect(await screen.findByRole('heading', { name: 'Continue your research.' })).toBeVisible()
  })

  it('leaves the page root empty while a session is renewed, so the loading message in index.css shows', async () => {
    const value = context(true)
    let finishRenewal = () => {}
    value.auth.getUser = vi.fn(() => new Promise<{ id: string; email: string }>(resolve => { finishRenewal = () => resolve({ id: 'user-1', email: 'user@example.test' }) }))
    const router = makeRouter(value, createMemoryHistory({ initialEntries: ['/settings'] }))
    const { container } = render(<AppContextProvider value={value}><QueryClientProvider client={value.queryClient}><RouterProvider router={router} /></QueryClientProvider></AppContextProvider>)
    await waitFor(() => expect(value.auth.getUser).toHaveBeenCalled())
    expect(container).toBeEmptyDOMElement()
    await act(async () => finishRenewal())
    expect(await screen.findByRole('heading', { name: 'Settings' })).toBeVisible()
  })

  it('supports embedded Cognito account and recovery flows', async () => {
    let passwordAuthenticated = false
    const passwordSignIn = vi.fn(async () => { passwordAuthenticated = true })
    const getUser = vi.fn(async () => passwordAuthenticated ? { id: 'user-1', email: 'user@example.test' } : null)
    const signUp = vi.fn(async () => 'confirmation-required' as const)
    const confirmSignUp = vi.fn(async () => {})
    const requestPasswordReset = vi.fn(async () => {})
    const confirmPasswordReset = vi.fn(async () => {})
    const router = await renderPath('/auth', false, undefined, undefined, { getUser, passwordSignIn, signUp, confirmSignUp, requestPasswordReset, confirmPasswordReset })

    fireEvent.change(screen.getByLabelText('Email'), { target: { value: 'user@example.test' } })
    fireEvent.change(screen.getByLabelText(/^Password/), { target: { value: 'Password123!Secure' } })
    fireEvent.click(screen.getByRole('button', { name: 'Sign in' }))
    await waitFor(() => expect(passwordSignIn).toHaveBeenCalledWith('user@example.test', 'Password123!Secure'))
    await waitFor(() => expect(router.state.location.pathname).toBe('/dashboard'))

    cleanupView()
    await renderPath('/auth', false, undefined, undefined, { signUp, confirmSignUp, requestPasswordReset, confirmPasswordReset })
    fireEvent.click(screen.getByRole('button', { name: 'Create an account' }))
    fireEvent.change(screen.getByLabelText('First name'), { target: { value: 'Avery' } })
    fireEvent.change(screen.getByLabelText('Last name'), { target: { value: 'Investor' } })
    fireEvent.change(screen.getByLabelText('Email'), { target: { value: 'user@example.test' } })
    fireEvent.change(screen.getByLabelText(/^Password/), { target: { value: 'Password123!Secure' } })
    fireEvent.click(screen.getByRole('button', { name: 'Create account' }))
    expect(await screen.findByRole('heading', { name: 'Confirm your account.' })).toBeVisible()
    fireEvent.change(screen.getByLabelText('Verification code'), { target: { value: '123456' } })
    fireEvent.click(screen.getByRole('button', { name: 'Confirm account' }))
    await waitFor(() => expect(confirmSignUp).toHaveBeenCalledWith('user@example.test', '123456'))
    await waitFor(() => expect(screen.getByRole('heading', { name: 'Company research' })).toBeVisible())

    cleanupView()
    await renderPath('/auth', false, undefined, undefined, { requestPasswordReset, confirmPasswordReset })
    fireEvent.click(screen.getByRole('button', { name: 'Forgot password?' }))
    fireEvent.change(screen.getByLabelText('Email'), { target: { value: 'user@example.test' } })
    fireEvent.click(screen.getByRole('button', { name: 'Send recovery code' }))
    expect(await screen.findByRole('button', { name: 'Set new password' })).toBeVisible()
    expect(screen.getByRole('button', { name: /Resend in 30s/ })).toBeDisabled()
    fireEvent.change(screen.getByLabelText('Verification code'), { target: { value: '654321' } })
    fireEvent.change(screen.getByLabelText(/^Password/), { target: { value: 'NewPassword123!Secure' } })
    fireEvent.click(screen.getByRole('button', { name: 'Set new password' }))
    await waitFor(() => expect(confirmPasswordReset).toHaveBeenCalledWith('user@example.test', '654321', 'NewPassword123!Secure'))
  })

  it('recovers an unconfirmed sign-in with a resent code', async () => {
    let authenticated = false
    const passwordSignIn = vi.fn()
      .mockRejectedValueOnce(Object.assign(new Error('User is not confirmed.'), { name: 'UserNotConfirmedException' }))
      .mockImplementationOnce(async () => { authenticated = true })
    const getUser = vi.fn(async () => authenticated ? { id: 'user-1', email: 'user@example.test' } : null)
    const confirmSignUp = vi.fn(async () => {})
    const resendConfirmationCode = vi.fn(async () => {})
    const router = await renderPath('/auth', false, undefined, undefined, { getUser, passwordSignIn, confirmSignUp, resendConfirmationCode })

    fireEvent.change(screen.getByLabelText('Email'), { target: { value: 'user@example.test' } })
    fireEvent.change(screen.getByLabelText(/^Password/), { target: { value: 'Password123!Secure' } })
    fireEvent.click(screen.getByRole('button', { name: 'Sign in' }))
    expect(await screen.findByRole('heading', { name: 'Confirm your account.' })).toBeVisible()
    await waitFor(() => expect(resendConfirmationCode).toHaveBeenCalledWith('user@example.test'))
    expect(await screen.findByText(/We sent a new code/)).toBeVisible()
    expect(screen.getByRole('button', { name: /Resend in 30s/ })).toBeDisabled()
    fireEvent.change(screen.getByLabelText('Verification code'), { target: { value: '123456' } })
    fireEvent.click(screen.getByRole('button', { name: 'Confirm account' }))
    await waitFor(() => expect(router.state.location.pathname).toBe('/dashboard'))
    expect(confirmSignUp).toHaveBeenCalledWith('user@example.test', '123456')
    expect(passwordSignIn).toHaveBeenCalledTimes(2)
  })

  it('sends a new code when an unfinished sign-up is started again', async () => {
    const signUp = vi.fn(async () => { throw Object.assign(new Error('exists'), { name: 'UsernameExistsException' }) })
    const fill = () => {
      fireEvent.click(screen.getByRole('button', { name: 'Create an account' }))
      fireEvent.change(screen.getByLabelText('First name'), { target: { value: 'Avery' } })
      fireEvent.change(screen.getByLabelText('Last name'), { target: { value: 'Investor' } })
      fireEvent.change(screen.getByLabelText('Email'), { target: { value: 'user@example.test' } })
      fireEvent.change(screen.getByLabelText(/^Password/), { target: { value: 'Password123!Secure' } })
      fireEvent.click(screen.getByRole('button', { name: 'Create account' }))
    }
    const resendConfirmationCode = vi.fn(async () => {})
    await renderPath('/auth', false, undefined, undefined, { signUp, resendConfirmationCode })
    fill()
    expect(await screen.findByRole('heading', { name: 'Confirm your account.' })).toBeVisible()
    expect(resendConfirmationCode).toHaveBeenCalledWith('user@example.test')

    cleanupView()
    sessionStorage.clear()
    const alreadyConfirmed = vi.fn(async () => { throw Object.assign(new Error('User is already confirmed.'), { name: 'InvalidParameterException' }) })
    await renderPath('/auth', false, undefined, undefined, { signUp, resendConfirmationCode: alreadyConfirmed })
    fill()
    expect(await screen.findByText(/An account already uses this email/)).toBeVisible()
    expect(screen.getByRole('button', { name: 'Create account' })).toBeVisible()
  })

  it('lets the user retry when the automatic code cannot be sent', async () => {
    const passwordSignIn = vi.fn(async () => { throw Object.assign(new Error('unconfirmed'), { name: 'UserNotConfirmedException' }) })
    const resendConfirmationCode = vi.fn(async () => { throw Object.assign(new Error('limit'), { name: 'LimitExceededException' }) })
    await renderPath('/auth', false, undefined, undefined, { passwordSignIn, resendConfirmationCode })
    fireEvent.change(screen.getByLabelText('Email'), { target: { value: 'user@example.test' } })
    fireEvent.change(screen.getByLabelText(/^Password/), { target: { value: 'Password123!Secure' } })
    fireEvent.click(screen.getByRole('button', { name: 'Sign in' }))
    expect(await screen.findByRole('heading', { name: 'Confirm your account.' })).toBeVisible()
    expect(await screen.findByText(/Too many attempts/)).toBeVisible()
    await waitFor(() => expect(screen.getByRole('button', { name: 'Send a new code' })).toBeEnabled())
  })

  it('keeps confirmation retryable after a delivery or code error', async () => {
    const resendConfirmationCode = vi.fn()
      .mockRejectedValueOnce(Object.assign(new Error('provider detail'), { name: 'LimitExceededException' }))
      .mockResolvedValueOnce(undefined)
    const confirmSignUp = vi.fn()
      .mockRejectedValueOnce(Object.assign(new Error('provider detail'), { name: 'CodeMismatchException' }))
      .mockResolvedValueOnce(undefined)
    await renderPath('/auth', false, undefined, undefined, { resendConfirmationCode, confirmSignUp })

    fireEvent.click(screen.getByRole('button', { name: 'Confirm your email' }))
    fireEvent.change(screen.getByLabelText('Email'), { target: { value: 'user@example.test' } })
    fireEvent.click(screen.getByRole('button', { name: 'Send a new code' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('Too many attempts')
    expect(screen.queryByText('provider detail')).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'Send a new code' }))
    await waitFor(() => expect(resendConfirmationCode).toHaveBeenCalledTimes(2))
    fireEvent.change(screen.getByLabelText('Verification code'), { target: { value: '000000' } })
    fireEvent.click(screen.getByRole('button', { name: 'Confirm account' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('That code is incorrect')
    fireEvent.change(screen.getByLabelText('Verification code'), { target: { value: '123456' } })
    fireEvent.click(screen.getByRole('button', { name: 'Confirm account' }))
    await waitFor(() => expect(confirmSignUp).toHaveBeenCalledTimes(2))
    expect(await screen.findByText('Email confirmed. Sign in to continue.')).toBeVisible()
  })

  it('does not render an unexpected provider error on the sign-in surface', async () => {
    const passwordSignIn = vi.fn(async () => { throw new Error('sensitive provider payload') })
    await renderPath('/auth', false, undefined, undefined, { passwordSignIn })

    fireEvent.change(screen.getByLabelText('Email'), { target: { value: 'user@example.test' } })
    fireEvent.change(screen.getByLabelText(/^Password/), { target: { value: 'Password123!Secure' } })
    fireEvent.click(screen.getByRole('button', { name: 'Sign in' }))

    expect(await screen.findByRole('alert')).toHaveTextContent('We could not sign you in')
    expect(screen.queryByText('sensitive provider payload')).not.toBeInTheDocument()
  })

  it('restores an unfinished confirmation without storing its password or code', async () => {
    const signUp = vi.fn(async () => 'confirmation-required' as const)
    await renderPath('/auth', false, undefined, undefined, { signUp })
    fireEvent.click(screen.getByRole('button', { name: 'Create an account' }))
    fireEvent.change(screen.getByLabelText('First name'), { target: { value: 'Avery' } })
    fireEvent.change(screen.getByLabelText('Last name'), { target: { value: 'Investor' } })
    fireEvent.change(screen.getByLabelText('Email'), { target: { value: 'user@example.test' } })
    fireEvent.change(screen.getByLabelText(/^Password/), { target: { value: 'Password123!Secure' } })
    fireEvent.click(screen.getByRole('button', { name: 'Create account' }))
    expect(await screen.findByRole('heading', { name: 'Confirm your account.' })).toBeVisible()
    fireEvent.change(screen.getByLabelText('Verification code'), { target: { value: '123456' } })

    expect(sessionStorage.getItem('indus:pending-auth-flow')).toContain('user@example.test')
    const storedValues = Array.from({ length: sessionStorage.length }, (_, index) => sessionStorage.getItem(sessionStorage.key(index)!)).join(' ')
    expect(storedValues).not.toContain('Password123!Secure')
    expect(storedValues).not.toContain('123456')
    cleanupView()

    await renderPath('/auth', false)
    expect(await screen.findByRole('heading', { name: 'Confirm your account.' })).toBeVisible()
    expect(screen.getByLabelText('Email')).toHaveValue('user@example.test')
    expect(screen.getByLabelText('Verification code')).toHaveValue('')
    expect(screen.getByRole('button', { name: /Resend in 30s/ })).toBeDisabled()
  })

  it('keeps resend blocked across screen changes and allows it after elapsed time', async () => {
    const resendConfirmationCode = vi.fn(async () => {})
    await renderPath('/auth', false, undefined, undefined, { resendConfirmationCode })
    fireEvent.click(screen.getByRole('button', { name: 'Confirm your email' }))
    fireEvent.change(screen.getByLabelText('Email'), { target: { value: 'user@example.test' } })
    fireEvent.click(screen.getByRole('button', { name: 'Send a new code' }))
    await waitFor(() => expect(resendConfirmationCode).toHaveBeenCalledTimes(1))
    fireEvent.click(screen.getByRole('button', { name: 'Back to sign in' }))
    fireEvent.click(screen.getByRole('button', { name: 'Confirm your email' }))
    expect(screen.getByRole('button', { name: /Resend in 30s/ })).toBeDisabled()

    const currentTime = Date.now()
    vi.spyOn(Date, 'now').mockReturnValue(currentTime + 31_000)
    act(() => { document.dispatchEvent(new Event('visibilitychange')) })
    fireEvent.click(screen.getByRole('button', { name: 'Send a new code' }))
    await waitFor(() => expect(resendConfirmationCode).toHaveBeenCalledTimes(2))
  })

  it('rejects a duplicate confirmation submit while the first request is running', async () => {
    let finishConfirmation: (() => void) | undefined
    const confirmSignUp = vi.fn(() => new Promise<void>(resolve => { finishConfirmation = resolve }))
    await renderPath('/auth', false, undefined, undefined, { confirmSignUp })
    fireEvent.click(screen.getByRole('button', { name: 'Confirm your email' }))
    fireEvent.change(screen.getByLabelText('Email'), { target: { value: 'user@example.test' } })
    fireEvent.change(screen.getByLabelText('Verification code'), { target: { value: '123456' } })
    const form = screen.getByRole('button', { name: 'Confirm account' }).closest('form')!
    fireEvent.submit(form)
    fireEvent.submit(form)
    expect(confirmSignUp).toHaveBeenCalledTimes(1)
    finishConfirmation?.()
    expect(await screen.findByText('Email confirmed. Sign in to continue.')).toBeVisible()
  })

  it('hands off to sign-in when automatic sign-in fails after confirmation', async () => {
    const passwordSignIn = vi.fn(async () => { throw Object.assign(new Error('provider detail'), { name: 'NotAuthorizedException' }) })
    await renderPath('/auth', false, undefined, undefined, { passwordSignIn })
    fireEvent.click(screen.getByRole('button', { name: 'Create an account' }))
    fireEvent.change(screen.getByLabelText('First name'), { target: { value: 'Avery' } })
    fireEvent.change(screen.getByLabelText('Last name'), { target: { value: 'Investor' } })
    fireEvent.change(screen.getByLabelText('Email'), { target: { value: 'user@example.test' } })
    fireEvent.change(screen.getByLabelText(/^Password/), { target: { value: 'Password123!Secure' } })
    fireEvent.click(screen.getByRole('button', { name: 'Create account' }))
    expect(await screen.findByRole('heading', { name: 'Confirm your account.' })).toBeVisible()
    fireEvent.change(screen.getByLabelText('Verification code'), { target: { value: '123456' } })
    fireEvent.click(screen.getByRole('button', { name: 'Confirm account' }))

    expect(await screen.findByText('Email confirmed. Sign in to continue.')).toBeVisible()
    expect(screen.getByRole('heading', { name: 'Continue your research.' })).toBeVisible()
    expect(screen.queryByText('provider detail')).not.toBeInTheDocument()
  })

  it('can resend a password recovery code after the cooldown', async () => {
    const requestPasswordReset = vi.fn(async () => {})
    await renderPath('/auth', false, undefined, undefined, { requestPasswordReset })
    fireEvent.click(screen.getByRole('button', { name: 'Forgot password?' }))
    fireEvent.change(screen.getByLabelText('Email'), { target: { value: 'user@example.test' } })
    fireEvent.click(screen.getByRole('button', { name: 'Send recovery code' }))
    expect(await screen.findByRole('button', { name: 'Set new password' })).toBeVisible()
    expect(requestPasswordReset).toHaveBeenCalledTimes(1)

    const currentTime = Date.now()
    vi.spyOn(Date, 'now').mockReturnValue(currentTime + 31_000)
    act(() => { document.dispatchEvent(new Event('visibilitychange')) })
    fireEvent.click(screen.getByRole('button', { name: 'Send a new code' }))
    await waitFor(() => expect(requestPasswordReset).toHaveBeenCalledTimes(2))
    expect(screen.getByText('If this email can receive a code, check its inbox and spam folder.')).toBeVisible()
  })

  it('renders the authenticated dashboard with an empty watchlist state', async () => {
    await renderPath('/dashboard', true)
    expect(await screen.findByRole('heading', { name: 'Company research' })).toBeVisible()
    expect(await screen.findByText('No instruments yet')).toBeVisible()
  })

  it('shows a company with its price, chart, and grouped fundamentals', async () => {
    await renderPath('/company/aapl', true)
    expect(await screen.findByRole('heading', { name: 'AAPL', level: 1 })).toBeVisible()
    expect(within(screen.getByRole('group', { name: 'Latest price' })).getByText('$218.27')).toBeVisible()
    expect(await screen.findByRole('img', { name: 'AAPL chart' })).toBeVisible()
    expect(screen.getByRole('heading', { name: 'Valuation' })).toBeVisible()
    expect(screen.getByRole('button', { name: 'What Market Cap means' })).toBeVisible()
    expect(screen.getByText(/^\$3\.2/)).toBeVisible()
    expect(screen.getByText('25.0%')).toBeVisible()
    expect(screen.queryByText('market_cap')).not.toBeInTheDocument()
    expect(screen.getByText(/AAPL is trading at \$218\.27/)).toBeVisible()
    expect(screen.queryByText(/^Sources?:/)).not.toBeInTheDocument()
  })

  it('explains fundamentals on demand with one request and hands a follow-up to the chat', async () => {
    const mutation = vi.fn((path: string) => path === '/v1/chat'
      ? { conversation_id: '00000000-0000-4000-8000-000000000010', message: { role: 'assistant', content: 'Compare it with operating margin.' }, sources: [], usage: { input_tokens: 1, output_tokens: 1 } }
      : { symbol: 'AAPL', as_of: now, explanations: [{ metric: 'net_margin', explanation: 'A quarter of revenue becomes profit.', signal: 'positive' }, { metric: 'market_cap', explanation: 'A very large company.', signal: 'neutral' }] })
    await renderPath('/company/AAPL', true, undefined, mutation)
    const margin = await screen.findByRole('button', { name: 'AI insight: Net Margin 25.0%' })
    expect(mutation).not.toHaveBeenCalled()
    fireEvent.click(margin)
    expect(await screen.findByText('A quarter of revenue becomes profit.')).toBeVisible()
    expect(screen.getByText('Positive')).toBeVisible()
    fireEvent.scroll(window)
    expect(screen.getByText('A quarter of revenue becomes profit.')).toBeVisible()
    fireEvent.keyDown(window, { key: 'Escape' })
    expect(screen.queryByText('A quarter of revenue becomes profit.')).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: /AI insight: Market Cap/ }))
    expect(await screen.findByText('A very large company.')).toBeVisible()
    expect(mutation).toHaveBeenCalledTimes(1)
    expect(mutation).toHaveBeenCalledWith('/v1/explanations', 'POST', { symbol: 'AAPL', metrics: ['market_cap', 'net_margin'] }, expect.stringMatching(/^[0-9a-f-]{36}$/))
    fireEvent.click(screen.getByRole('button', { name: 'Ask a follow-up' }))
    expect(await screen.findByText('Compare it with operating margin.')).toBeVisible()
  })

  it('explains an insight failure and retries it only when asked', async () => {
    let failures = 0
    const mutation = vi.fn(() => { if (failures++ === 0) throw new ApiError('limited', 429); return { symbol: 'AAPL', as_of: now, explanations: [{ metric: 'net_margin', explanation: 'Recovered insight.' }] } })
    await renderPath('/company/AAPL', true, undefined, mutation)
    fireEvent.click(await screen.findByRole('button', { name: /AI insight: Net Margin/ }))
    expect(await screen.findByText(/reached the limit for AI insights/)).toBeVisible()
    expect(mutation).toHaveBeenCalledTimes(1)
    fireEvent.click(screen.getByRole('button', { name: 'Try again' }))
    expect(await screen.findByText('Recovered insight.')).toBeVisible()
  })

  it('shows what a metric means without spending an AI request', async () => {
    const mutation = vi.fn()
    await renderPath('/company/AAPL', true, undefined, mutation)
    fireEvent.click(await screen.findByRole('button', { name: 'What Net Margin means' }))
    expect(screen.getByText(/share of revenue left as profit/)).toBeVisible()
    fireEvent.pointerDown(document.body)
    expect(screen.queryByText(/share of revenue left as profit/)).not.toBeInTheDocument()
    expect(mutation).not.toHaveBeenCalled()
  })

  it('holds a conversation about the company and recovers from a failed answer', async () => {
    let calls = 0
    const mutation = vi.fn((_path: string, _method: string, _body: unknown) => {
      calls += 1
      if (calls === 2) throw new Error('provider detail')
      return { conversation_id: '00000000-0000-4000-8000-000000000010', message: { role: 'assistant', content: `Answer ${calls}` }, sources: [], usage: { input_tokens: 1, output_tokens: 1 } }
    })
    await renderPath('/company/AAPL', true, undefined, mutation)
    fireEvent.click(await screen.findByRole('button', { name: 'What do the margins say about earnings quality?' }))
    expect(await screen.findByText('Answer 1')).toBeVisible()
    fireEvent.change(screen.getByLabelText('Ask about AAPL'), { target: { value: 'And the risk?' } })
    fireEvent.click(screen.getByRole('button', { name: 'Send question' }))
    expect(await screen.findByText('Indus could not answer that.')).toBeVisible()
    expect(screen.queryByText(/provider detail/)).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'Try again' }))
    expect(await screen.findByText('Answer 3')).toBeVisible()
    expect(mutation.mock.calls[2][2]).toEqual({ symbol: 'AAPL', messages: [
      { role: 'user', content: 'What do the margins say about earnings quality?' }, { role: 'assistant', content: 'Answer 1' }, { role: 'user', content: 'And the risk?' }] })
  })

  it('adds and removes a favorite from the company page', async () => {
    const favorite = { id: '00000000-0000-4000-8000-000000000007', symbol: 'BTC/USD', instrument_type: 'crypto', created_at: now }
    let items: unknown[] = []
    const mutation = vi.fn((_path: string, method: string) => { items = method === 'POST' ? [favorite] : []; return method === 'POST' ? favorite : undefined })
    await renderPath('/company/BTC%2FUSD', true, path => path.startsWith('/v1/favorites') ? { next_cursor: null, items } : responseFor(path), mutation)
    const add = await screen.findByRole('button', { name: 'Favorite' })
    await waitFor(() => expect(add).toBeEnabled())
    fireEvent.click(add)
    fireEvent.click(await screen.findByRole('button', { name: 'Favorited' }))
    expect(await screen.findByRole('button', { name: 'Favorite' })).toBeVisible()
    expect(mutation.mock.calls.map(call => call.slice(0, 2))).toEqual([['/v1/favorites', 'POST'], [`/v1/favorites/${favorite.id}`, 'DELETE']])
  })

  it('generates a grounded company research brief on demand', async () => {
    const mutation = vi.fn(() => ({ conversation_id: '00000000-0000-4000-8000-000000000010', message: { role: 'assistant', content: 'Apple has durable cash flow.' }, sources: [{ label: 'yahoo:spark:AAPL', as_of: now }], usage: { input_tokens: 20, output_tokens: 8 } }))
    await renderPath('/company/AAPL', true, undefined, mutation)
    fireEvent.click(await screen.findByRole('button', { name: 'Generate brief' }))
    expect(await screen.findByText('Apple has durable cash flow.')).toBeVisible()
    expect(mutation).toHaveBeenCalledWith('/v1/chat', 'POST', expect.objectContaining({ symbol: 'AAPL' }), expect.stringMatching(/^[0-9a-f-]{36}$/))
  })

  it('renders loading and empty resource states', async () => {
    let release: ((value: unknown) => void) | undefined
    const pending = new Promise(resolve => { release = resolve })
    renderPath('/favorites', true, () => pending)
    expect(await screen.findByRole('status')).toHaveTextContent('Loading data')
    release?.({ next_cursor: null, items: [] })
    expect(await screen.findByText('No favorites yet')).toBeVisible()
  })

  it('renders a bounded error state when a contract request fails', async () => {
    await renderPath('/portfolios', true, async () => { throw new Error('provider payload must not render') })
    expect(await screen.findByRole('alert', {}, { timeout: 3000 })).toHaveTextContent('Data is temporarily unavailable')
    expect(screen.queryByText(/provider payload/)).not.toBeInTheDocument()
  })

  it('renders successful favorite, portfolio, report, and settings contracts', async () => {
    const fixtures: Record<string, unknown> = {
      '/v1/favorites?page_size=100': { next_cursor: null, items: [{ id: '00000000-0000-4000-8000-000000000002', symbol: 'AAPL', instrument_type: 'equity', created_at: now }] },
      '/v1/portfolios?page_size=100': { next_cursor: null, items: [{ id: '00000000-0000-4000-8000-000000000003', name: 'Long term', base_currency: 'USD', created_at: now, updated_at: now }] },
      '/v1/reports?page_size=100': { next_cursor: null, items: [{ id: '00000000-0000-4000-8000-000000000004', symbol: 'MSFT', title: 'Microsoft research', status: 'completed', created_at: now, updated_at: now }] },
    }
    await renderPath('/favorites', true, path => fixtures[path] ?? responseFor(path))
    expect(await screen.findByText('AAPL')).toBeVisible()
    cleanupView()
    await renderPath('/portfolios', true, path => fixtures[path] ?? responseFor(path))
    expect(await screen.findByText('Long term')).toBeVisible()
    cleanupView()
    await renderPath('/reports', true, path => fixtures[path] ?? responseFor(path))
    expect(await screen.findByText('Microsoft research')).toBeVisible()
    cleanupView()
    await renderPath('/settings', true)
    expect(await screen.findByDisplayValue('Avery Investor')).toBeVisible()
  })

  it('submits searches to the bounded instrument endpoint', async () => {
    const resolver = vi.fn((path: string) => path.startsWith('/v1/instruments/search') ? { next_cursor: null, items: [{ symbol: 'NVDA', name: 'NVIDIA Corporation', instrument_type: 'equity', exchange: 'NASDAQ' }] } : responseFor(path))
    await renderPath('/search', true, resolver)
    fireEvent.change(screen.getByLabelText('Search instruments'), { target: { value: 'nvidia' } })
    fireEvent.click(screen.getByRole('button', { name: 'Search' }))
    expect(await screen.findByText('NVIDIA Corporation · NASDAQ')).toBeVisible()
    expect(resolver).toHaveBeenCalledWith('/v1/instruments/search?q=nvidia&page_size=20')
  })

  it('renders non-streaming crypto discovery from the instrument contract', async () => {
    const resolver = vi.fn((path: string) => path.startsWith('/v1/instruments/search') ? { next_cursor: null, items: [{ symbol: 'BTC/USD', name: 'Bitcoin', instrument_type: 'crypto', exchange: 'Alpaca' }, { symbol: 'COIN', name: 'Coinbase', instrument_type: 'equity' }] } : responseFor(path))
    await renderPath('/crypto', true, resolver)
    expect(await screen.findByText('Bitcoin')).toBeVisible()
    expect(screen.queryByText('Coinbase')).not.toBeInTheDocument()
    expect(screen.getByRole('status')).toHaveTextContent('Feed stale')
    expect(resolver).toHaveBeenCalledWith('/v1/instruments/search?q=crypto&page_size=20')
  })

  it('invokes an idempotent Rails mutation from the favorites view', async () => {
    const mutation = vi.fn(() => ({ id: '00000000-0000-4000-8000-000000000005', symbol: 'TSLA', instrument_type: 'equity', created_at: now }))
    await renderPath('/favorites', true, undefined, mutation)
    await screen.findByText('No favorites yet')
    fireEvent.change(screen.getByLabelText('Symbol'), { target: { value: 'tsla' } })
    fireEvent.click(screen.getByRole('button', { name: 'Add' }))
    await waitFor(() => expect(mutation).toHaveBeenCalled())
    expect(mutation).toHaveBeenCalledWith('/v1/favorites', 'POST', { symbol: 'TSLA', instrument_type: 'equity' }, expect.stringMatching(/^[0-9a-f-]{36}$/))
  })

  it('polls active reports until they reach a terminal state', async () => {
    const id = '00000000-0000-4000-8000-000000000006'
    const resolver = vi.fn(() => ({ next_cursor: null, items: [{ id, symbol: 'AAPL', title: 'Apple research',
      status: resolver.mock.calls.length > 1 ? 'completed' : 'queued', created_at: now, updated_at: now }] }))

    await renderPath('/reports', true, resolver)

    expect(await screen.findByText('queued')).toBeVisible()
    expect(await screen.findByText('completed', {}, { timeout: 3_500 })).toBeVisible()
    expect(resolver).toHaveBeenCalledTimes(2)
  }, 5_000)

  it('requests cancellation for active reports and applies the returned terminal state', async () => {
    const id = '00000000-0000-4000-8000-000000000007'
    const report = { id, symbol: 'MSFT', title: 'Microsoft research', status: 'generating', created_at: now, updated_at: now }
    const mutation = vi.fn(() => ({ ...report, status: 'cancelled' }))
    await renderPath('/reports', true, () => ({ next_cursor: null, items: [report] }), mutation)

    fireEvent.click(await screen.findByRole('button', { name: 'Cancel' }))

    await waitFor(() => expect(mutation).toHaveBeenCalled())
    expect(mutation).toHaveBeenCalledWith(`/v1/reports/${id}/cancel`, 'POST', undefined, expect.stringMatching(/^[0-9a-f-]{36}$/))
    expect(await screen.findByText('cancelled')).toBeVisible()
    expect(screen.queryByRole('button', { name: 'Cancel' })).not.toBeInTheDocument()
  })

  it('keeps an active report visible when cancellation fails without exposing provider details', async () => {
    const id = '00000000-0000-4000-8000-000000000008'
    const report = { id, symbol: 'NVDA', title: 'NVIDIA research', status: 'generating', created_at: now, updated_at: now }
    const mutation = vi.fn(async () => { throw new Error('temporal.internal.example refused the request') })
    await renderPath('/reports', true, () => ({ next_cursor: null, items: [report] }), mutation)

    fireEvent.click(await screen.findByRole('button', { name: 'Cancel' }))

    expect(await screen.findByRole('alert')).toHaveTextContent('The report cancellation could not be requested.')
    expect(screen.queryByText(/temporal\.internal/)).not.toBeInTheDocument()
    expect(screen.getByText('generating')).toBeVisible()
    expect(screen.getByRole('button', { name: 'Cancel' })).toBeEnabled()
  })

  it('deletes a favorite by its unambiguous resource identifier', async () => {
    const id = '00000000-0000-4000-8000-000000000002'
    const mutation = vi.fn(() => undefined)
    await renderPath('/favorites', true, path => path === '/v1/favorites?page_size=100'
      ? { next_cursor: null, items: [{ id, symbol: 'AAPL', instrument_type: 'equity', created_at: now }] }
      : responseFor(path), mutation)

    fireEvent.click(await screen.findByRole('button', { name: 'Remove' }))

    await waitFor(() => expect(mutation).toHaveBeenCalled())
    expect(mutation).toHaveBeenCalledWith(`/v1/favorites/${id}`, 'DELETE', undefined, expect.stringMatching(/^[0-9a-f-]{36}$/))
  })

  it('redirects an authenticated user away from the sign-in page', async () => {
    const router = await renderPath('/auth', true)

    expect(router.state.location.pathname).toBe('/dashboard')
    expect(await screen.findByRole('heading', { name: 'Company research' })).toBeVisible()
  })

  it('offers Google first and password second, then opens the password form', async () => {
    const startGoogleSignIn = vi.fn(async () => {})
    await renderPath('/auth?redirect=%2Fcompany%2FAAPL', false, undefined, undefined, { googleSignInAvailable: true, startGoogleSignIn })
    expect(screen.getAllByRole('button').map(button => button.textContent)).toEqual(['Sign in with Google', 'Sign in with password'])
    expect(screen.queryByLabelText('Email')).not.toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: 'Sign in with Google' }))
    await waitFor(() => expect(startGoogleSignIn).toHaveBeenCalledWith('/company/AAPL'))

    await waitFor(() => expect(screen.getByRole('button', { name: 'Sign in with password' })).toBeEnabled())
    fireEvent.click(screen.getByRole('button', { name: 'Sign in with password' }))
    expect(screen.getByLabelText('Email')).toBeVisible()
    expect(screen.getByRole('button', { name: 'Create an account' })).toBeVisible()
    fireEvent.click(screen.getByRole('button', { name: 'Other sign-in options' }))
    expect(screen.getByRole('button', { name: 'Sign in with Google' })).toBeVisible()
  })

  it('finishes a Google sign-in at the requested page but never off-site', async () => {
    for (const [destination, expected] of [['/company/AAPL', '/company/AAPL'], ['//evil.test', '/dashboard']]) {
      let signedIn = false
      const completeGoogleSignIn = vi.fn(async (query: URLSearchParams) => { expect(query.get('code')).toBe('abc'); signedIn = true; return destination })
      const getUser = vi.fn(async () => signedIn ? { id: 'user-1' } : null)
      const router = await renderPath('/auth/callback?code=abc&state=s-1', false, undefined, undefined, { completeGoogleSignIn, getUser })
      await waitFor(() => expect(router.state.location.pathname).toBe(expected))
      expect(completeGoogleSignIn).toHaveBeenCalledOnce()
      cleanupView()
    }
  })

  it('returns to the sign-in options when Google sign-in fails', async () => {
    const completeGoogleSignIn = vi.fn(async () => { throw new Error('provider detail') })
    const router = await renderPath('/auth/callback?error=access_denied', false, undefined, undefined, { googleSignInAvailable: true, completeGoogleSignIn })
    await waitFor(() => expect(router.state.location.pathname).toBe('/auth'))
    expect(await screen.findByRole('alert')).toHaveTextContent('Google sign-in did not finish.')
    expect(screen.queryByText(/provider detail/)).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Sign in with Google' })).toBeVisible()
  })

  it('goes straight to the password form when Google is not configured', async () => {
    await renderPath('/auth', false)
    expect(screen.getByLabelText('Email')).toBeVisible()
    expect(screen.getByLabelText('Password')).toBeVisible()
    expect(screen.queryByText(/Google|SSO/i)).not.toBeInTheDocument()
  })

  it.each(['/company/AAPL', '/company/BTC%2FUSD', '/reports'])('returns to %s after sign-in', async path => {
    const router = await renderPath(path, false)
    await waitFor(() => expect(router.state.location.pathname).toBe('/auth'))
    fireEvent.change(await screen.findByLabelText('Email'), { target: { value: 'user@example.test' } })
    fireEvent.change(screen.getByLabelText(/^Password/), { target: { value: 'Password123!Secure' } })
    fireEvent.click(screen.getByRole('button', { name: 'Sign in' }))
    await waitFor(() => expect(router.state.location.pathname).toBe(path))
  })

  it('sends a signed-in user to the requested page but never off-site', async () => {
    const router = await renderPath('/auth?redirect=%2Fcompany%2FAAPL', true)
    expect(router.state.location.pathname).toBe('/company/AAPL')
    cleanupView()
    const external = await renderPath('/auth?redirect=%2F%2Fevil.test', true)
    expect(external.state.location.pathname).toBe('/dashboard')
  })

  it('drops cached account data on sign out', async () => {
    const value = context(true)
    const router = makeRouter(value, createMemoryHistory({ initialEntries: ['/favorites'] }))
    render(<AppContextProvider value={value}><QueryClientProvider client={value.queryClient}><RouterProvider router={router} /></QueryClientProvider></AppContextProvider>)
    await screen.findByText('No favorites yet')
    expect(value.queryClient.getQueryData(['favorites'])).toBeDefined()
    fireEvent.click(screen.getByRole('button', { name: 'Sign out' }))
    await waitFor(() => expect(router.state.location.pathname).toBe('/auth'))
    await waitFor(() => expect(value.queryClient.getQueryData(['favorites'])).toBeUndefined())
  })

  it('explains an unknown symbol instead of reporting an outage', async () => {
    const resolver = vi.fn((path: string) => { if (path.startsWith('/v1/fundamentals/')) throw new ApiError('missing', 404); return responseFor(path) })
    await renderPath('/company/ZZZZ', true, resolver)
    expect(await screen.findByRole('heading', { name: 'No data for ZZZZ' })).toBeVisible()
    expect(resolver).toHaveBeenCalledTimes(1)
  })

  it('formats quotes and statements in their own currencies', async () => {
    await renderPath('/company/TSM', true, path => path.startsWith('/v1/fundamentals/')
      ? { symbol: 'TSM', as_of: now, source: 'yahoo', metrics: { regularMarketPrice: 256.16, currency: 'CAD', revenue_ttm: 4_900_000_000_000, financialCurrency: 'TWD', total_debt: 5, current_ratio: 2 } }
      : responseFor(path))
    expect((await screen.findAllByText('CA$256.16')).length).toBeGreaterThan(0)
    expect(screen.getByText('NT$4.9T')).toBeVisible()
    expect(screen.queryByText('financialCurrency')).not.toBeInTheDocument()
    expect(screen.getByText(/balance sheet shows NT\$5 in total debt and a current ratio of 2\.00×\./)).toBeVisible()
  })

  it('opens a completed report and explains a failed one', async () => {
    const id = '00000000-0000-4000-8000-000000000009'
    const report = { id, symbol: 'AAPL', title: 'Apple research', status: 'completed', created_at: now, updated_at: now }
    const detail = { ...report, summary: 'Margins held.', content: 'Overview\n\nFull analysis.', sources: [{ label: 'yahoo:spark:AAPL', as_of: now }] }
    await renderPath('/reports', true, path => path.startsWith('/v1/reports?') ? { next_cursor: null, items: [report] } : detail)
    fireEvent.click(await screen.findByRole('link', { name: /Apple research/ }))
    expect(await screen.findByText('Full analysis.')).toBeVisible()
    expect(screen.getByText('Margins held.')).toBeVisible()
    expect(screen.getByRole('heading', { name: 'Overview' })).toBeVisible()
    expect(screen.queryByText(/yahoo:spark/)).not.toBeInTheDocument()
    cleanupView()
    await renderPath(`/reports/${id}`, true, () => ({ ...report, status: 'failed', failure_code: 'internal_detail' }))
    expect(await screen.findByText('This report could not be generated')).toBeVisible()
    expect(screen.queryByText(/internal_detail/)).not.toBeInTheDocument()
  })

  it('saves slash-delimited favorites as crypto and explains duplicates', async () => {
    const mutation = vi.fn(async () => { throw new ApiError('conflict', 409) })
    await renderPath('/favorites', true, undefined, mutation)
    await screen.findByText('No favorites yet')
    fireEvent.change(screen.getByLabelText('Symbol'), { target: { value: 'btc/usd' } })
    fireEvent.click(screen.getByRole('button', { name: 'Add' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('already in your favorites')
    expect(mutation).toHaveBeenCalledWith('/v1/favorites', 'POST', { symbol: 'BTC/USD', instrument_type: 'crypto' }, expect.any(String))
  })

  it.each([['/favorites', 'Symbol', 'Add'], ['/reports', 'Company symbol', 'Generate']])('explains an unknown ticker on %s', async (path, field, button) => {
    await renderPath(path, true, path === '/reports' ? () => ({ next_cursor: null, items: [] }) : undefined, async () => { throw new ApiError('invalid', 422) })
    fireEvent.change(await screen.findByLabelText(field), { target: { value: 'ZZZZQQ' } })
    fireEvent.click(screen.getByRole('button', { name: button }))
    expect(await screen.findByRole('alert')).toHaveTextContent('That symbol was not found')
  })

  it('leaves the unfinished portfolios page out of the menu', async () => {
    await renderPath('/dashboard', true)
    expect(await screen.findByRole('link', { name: 'Reports' })).toBeInTheDocument()
    expect(screen.queryByRole('link', { name: 'Portfolios' })).not.toBeInTheDocument()
  })

  it('lets the display name be cleared and retyped', async () => {
    await renderPath('/settings', true, undefined, (_path, _method, body) => ({ ...responseFor('/v1/me') as object, ...body as object }))
    const input = await screen.findByLabelText('Display name')
    fireEvent.change(input, { target: { value: '' } })
    expect(input).toHaveValue('')
    fireEvent.change(input, { target: { value: 'New Name' } })
    fireEvent.click(screen.getByRole('button', { name: 'Save changes' }))
    expect(await screen.findByText('Settings saved.')).toBeVisible()
  })

  it('renders a stable not-found boundary', async () => {
    await renderPath('/not-a-route', false)

    expect(await screen.findByRole('heading', { name: 'Page not found' })).toBeVisible()
    expect(screen.getByRole('link', { name: 'Return to dashboard' })).toHaveAttribute('href', '/dashboard')
  })

  it('renders a bounded mutation error without provider detail', async () => {
    await renderPath('/favorites', true, undefined, async () => { throw new Error('sensitive provider detail') })
    await screen.findByText('No favorites yet')
    fireEvent.change(screen.getByLabelText('Symbol'), { target: { value: 'AAPL' } })
    fireEvent.click(screen.getByRole('button', { name: 'Add' }))

    expect(await screen.findByRole('alert')).toHaveTextContent('The favorite could not be updated')
    expect(screen.queryByText(/sensitive provider detail/)).not.toBeInTheDocument()
  })

  it('retries a failed read through the visible recovery control', async () => {
    let attempts = 0
    const resolver = vi.fn((path: string) => {
      if (path === '/v1/market/summary' && attempts++ < 2) throw new Error('temporary outage')
      return responseFor(path)
    })
    await renderPath('/dashboard', true, resolver)
    fireEvent.click(await screen.findByRole('button', { name: 'Retry' }))

    expect(await screen.findByText('No instruments yet')).toBeVisible()
    expect(resolver).toHaveBeenCalledTimes(3)
  })

  it('sends a bounded idempotent profile update', async () => {
    const mutation = vi.fn((_path: string, _method: string, body: unknown) => ({
      ...responseFor('/v1/me') as object,
      display_name: (body as { display_name: string }).display_name,
    }))
    await renderPath('/settings', true, undefined, mutation)
    fireEvent.change(await screen.findByLabelText('Display name'), { target: { value: 'Updated Investor' } })
    fireEvent.click(screen.getByRole('button', { name: 'Save changes' }))

    await waitFor(() => expect(mutation).toHaveBeenCalled())
    expect(mutation).toHaveBeenCalledWith('/v1/me', 'PATCH', { display_name: 'Updated Investor' }, expect.stringMatching(/^[0-9a-f-]{36}$/))
    expect(await screen.findByDisplayValue('Updated Investor')).toBeVisible()
  })
})

function cleanupView() { cleanup() }
