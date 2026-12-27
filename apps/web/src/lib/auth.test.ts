import { afterEach, describe, expect, it, vi } from 'vitest'
import { CognitoUser, CognitoUserPool } from 'amazon-cognito-identity-js'
import { createAuthAdapter } from './auth'

describe('authentication adapter selection', () => {
  afterEach(() => { vi.unstubAllEnvs(); vi.restoreAllMocks(); vi.unstubAllGlobals(); window.localStorage.clear(); window.sessionStorage.clear() })

  const token = (claims: object) => `e30.${btoa(JSON.stringify({ iat: Math.floor(Date.now() / 1000), exp: Math.floor(Date.now() / 1000) + 3600, ...claims }))}.sig`

  async function startedGoogleSignIn() {
    vi.stubEnv('VITE_COGNITO_HOSTED_UI', 'https://indus.auth.us-east-1.amazoncognito.com')
    const assign = vi.fn()
    vi.stubGlobal('location', { origin: 'https://indus.test', assign })
    const auth = configuredAdapter()
    await auth.startGoogleSignIn('/company/AAPL')
    return { auth, assign, url: new URL(assign.mock.calls[0][0] as string) }
  }

  it('signs in with Google through a PKCE code exchange and keeps the session', async () => {
    const { auth, assign, url } = await startedGoogleSignIn()
    expect(auth.googleSignInAvailable).toBe(true)
    expect(url.origin + url.pathname).toBe('https://indus.auth.us-east-1.amazoncognito.com/oauth2/authorize')
    expect(Object.fromEntries(url.searchParams)).toMatchObject({ identity_provider: 'Google', response_type: 'code', client_id: 'example-client', redirect_uri: 'https://indus.test/auth/callback', scope: 'openid email profile', code_challenge_method: 'S256' })

    const fetchMock = vi.fn(async (_url: string, _init: { body: URLSearchParams }) => ({ ok: true, json: async () => ({
      id_token: token({ sub: 'user-1', email: 'user@example.test', 'cognito:username': 'google_123' }), access_token: token({ sub: 'user-1' }), refresh_token: 'refresh',
    }) }))
    vi.stubGlobal('fetch', fetchMock)
    const query = new URLSearchParams({ code: 'one-time', state: url.searchParams.get('state')! })
    await expect(auth.completeGoogleSignIn(query)).resolves.toBe('/company/AAPL')

    const body = fetchMock.mock.calls[0][1].body
    expect(Object.fromEntries(body)).toMatchObject({ grant_type: 'authorization_code', client_id: 'example-client', code: 'one-time', redirect_uri: 'https://indus.test/auth/callback' })
    const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(body.get('code_verifier')!))
    expect(btoa(String.fromCharCode(...new Uint8Array(digest))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '')).toBe(url.searchParams.get('code_challenge'))

    await expect(auth.getUser()).resolves.toEqual({ id: 'user-1', email: 'user@example.test' })
    await expect(auth.accessToken()).resolves.toMatch(/^e30\./)
    await expect(auth.completeGoogleSignIn(query)).rejects.toThrow()
    expect(fetchMock).toHaveBeenCalledOnce()
    await expect(auth.signOut()).resolves.toBe(true)
    const [revokeUrl, revoke] = fetchMock.mock.calls[1] as unknown as [string, { headers: Record<string, string>, body: string }]
    expect(revokeUrl).toBe('https://cognito-idp.us-east-1.amazonaws.com/')
    expect(revoke.headers['X-Amz-Target']).toBe('AWSCognitoIdentityProviderService.RevokeToken')
    expect(JSON.parse(revoke.body)).toEqual({ Token: 'refresh', ClientId: 'example-client' })
    expect(assign).toHaveBeenLastCalledWith('https://indus.auth.us-east-1.amazoncognito.com/logout?client_id=example-client&logout_uri=https%3A%2F%2Findus.test%2Fauth')
    await expect(auth.getUser()).resolves.toBeNull()
  })

  it.each([
    ['a forged state', (_state: string) => ({ code: 'one-time', state: 'forged' })],
    ['a cancelled sign-in', (state: string) => ({ error: 'access_denied', state })],
  ])('rejects %s without exchanging a code', async (_name, params) => {
    const { auth, url } = await startedGoogleSignIn()
    const fetchMock = vi.fn()
    vi.stubGlobal('fetch', fetchMock)
    await expect(auth.completeGoogleSignIn(new URLSearchParams(params(url.searchParams.get('state')!) as Record<string, string>))).rejects.toThrow('not completed')
    expect(fetchMock).not.toHaveBeenCalled()
    await expect(auth.getUser()).resolves.toBeNull()
  })

  it('rejects a code Cognito refuses', async () => {
    const { auth, url } = await startedGoogleSignIn()
    vi.stubGlobal('fetch', vi.fn(async () => ({ ok: false })))
    await expect(auth.completeGoogleSignIn(new URLSearchParams({ code: 'bad', state: url.searchParams.get('state')! }))).rejects.toThrow('could not be verified')
    await expect(auth.getUser()).resolves.toBeNull()
  })

  it('does not offer Google without a hosted sign-in domain', async () => {
    vi.stubEnv('VITE_COGNITO_HOSTED_UI', '')
    const auth = configuredAdapter()
    expect(auth.googleSignInAvailable).toBe(false)
    await expect(auth.startGoogleSignIn('/dashboard')).rejects.toThrow('not configured')
  })

  function configuredAdapter() {
    vi.stubEnv('VITE_E2E_AUTH', 'false')
    vi.stubEnv('VITE_COGNITO_AUTHORITY', 'https://cognito-idp.us-east-1.amazonaws.com/us-east-1_example')
    vi.stubEnv('VITE_COGNITO_CLIENT_ID', 'example-client')
    return createAuthAdapter()
  }

  it('fails closed when identity configuration and the test flag are absent', async () => {
    vi.stubEnv('VITE_E2E_AUTH', 'false')
    vi.stubEnv('VITE_COGNITO_AUTHORITY', '')
    vi.stubEnv('VITE_COGNITO_CLIENT_ID', '')
    const auth = createAuthAdapter()
    expect(await auth.getUser()).toBeNull()
    expect(await auth.accessToken()).toBeNull()
    await expect(auth.passwordSignIn('user@example.test', 'Password123!Secure')).rejects.toThrow('Authentication is not configured')
  })

  it('requires both the build flag and explicit browser opt-in for test identity', async () => {
    vi.stubEnv('VITE_E2E_AUTH', 'true')
    const auth = createAuthAdapter()
    expect(await auth.getUser()).toBeNull()
    window.localStorage.setItem('indus:e2e-auth', 'true')
    expect(await auth.getUser()).toEqual({ id: 'e2e-user', email: 'investor@example.test' })
    expect(await auth.accessToken()).toBe('e2e-access-token')
  })

  it('supports the complete local E2E sign-in and sign-out lifecycle', async () => {
    vi.stubEnv('VITE_E2E_AUTH', 'true')
    const auth = createAuthAdapter()

    await auth.passwordSignIn('investor@example.test', 'Password123!Secure')
    expect(await auth.getUser()).toEqual({ id: 'e2e-user', email: 'investor@example.test' })
    expect(await auth.accessToken()).toBe('e2e-access-token')

    await auth.signOut()
    expect(await auth.getUser()).toBeNull()
    expect(await auth.accessToken()).toBeNull()
  })

  it('uses Cognito client flows for passwords, registration, and recovery', async () => {
    vi.spyOn(CognitoUser.prototype, 'authenticateUser').mockImplementation((_details, callbacks) => { callbacks.onSuccess({} as never); return undefined as never })
    vi.spyOn(CognitoUserPool.prototype, 'signUp').mockImplementation((_username, _password, _attributes, _validation, callback) => { callback?.(undefined, { userConfirmed: false } as never); return undefined as never })
    vi.spyOn(CognitoUser.prototype, 'confirmRegistration').mockImplementation((_code, _forceAlias, callback) => { callback(undefined, 'SUCCESS'); return undefined as never })
    const resendConfirmationCode = vi.spyOn(CognitoUser.prototype, 'resendConfirmationCode').mockImplementation(callback => { callback(undefined, {} as never); return undefined as never })
    vi.spyOn(CognitoUser.prototype, 'forgotPassword').mockImplementation(callbacks => { callbacks.inputVerificationCode?.({} as never); return undefined as never })
    vi.spyOn(CognitoUser.prototype, 'confirmPassword').mockImplementation((_code, _password, callbacks) => { callbacks.onSuccess('SUCCESS'); return undefined as never })

    const auth = configuredAdapter()
    await expect(auth.passwordSignIn?.('USER@EXAMPLE.TEST', 'password123')).resolves.toBeUndefined()
    await expect(auth.signUp?.('USER@EXAMPLE.TEST', 'password123', 'Avery', 'Investor')).resolves.toBe('confirmation-required')
    await expect(auth.confirmSignUp?.('USER@EXAMPLE.TEST', '123456')).resolves.toBeUndefined()
    await expect(auth.resendConfirmationCode('USER@EXAMPLE.TEST')).resolves.toBeUndefined()
    expect(resendConfirmationCode).toHaveBeenCalledOnce()
    await expect(auth.requestPasswordReset?.('USER@EXAMPLE.TEST')).resolves.toBeUndefined()
    await expect(auth.confirmPasswordReset?.('USER@EXAMPLE.TEST', '654321', 'newpassword123')).resolves.toBeUndefined()
  })

  it('turns an unexpected MFA setup challenge into a bounded sign-in error', async () => {
    vi.spyOn(CognitoUser.prototype, 'authenticateUser').mockImplementation((_details, callbacks) => {
      callbacks.mfaSetup?.('MFA_SETUP', {})
      return undefined as never
    })

    const auth = configuredAdapter()
    await expect(auth.passwordSignIn('user@example.test', 'Password123!Secure'))
      .rejects.toThrow('Multi-factor authentication is still enabled')
  })

  it('signs this device out even when Cognito cannot be reached', async () => {
    const { auth, url } = await startedGoogleSignIn()
    vi.stubGlobal('fetch', vi.fn(async () => ({ ok: true, json: async () => ({ id_token: token({ sub: 'user-1', 'cognito:username': 'google_123' }), access_token: token({ sub: 'user-1' }), refresh_token: 'refresh' }) })))
    await auth.completeGoogleSignIn(new URLSearchParams({ code: 'one-time', state: url.searchParams.get('state')! }))
    vi.stubGlobal('fetch', vi.fn(async () => { throw new TypeError('offline') }))
    await expect(auth.signOut()).resolves.toBe(true)
    await expect(auth.getUser()).resolves.toBeNull()
  })

  it('reads and clears a valid Cognito password session', async () => {
    const signOut = vi.fn()
    const session = {
      isValid: () => true,
      getIdToken: () => ({ payload: { sub: 'user-1', email: 'user@example.test' } }),
      getAccessToken: () => ({ getJwtToken: () => 'access-token' }),
    }
    vi.spyOn(CognitoUserPool.prototype, 'getCurrentUser').mockReturnValue({
      getSession: (callback: (error: Error | null, value: typeof session) => void) => callback(null, session),
      signOut,
    } as never)
    const auth = configuredAdapter()
    await expect(auth.getUser()).resolves.toEqual({ id: 'user-1', email: 'user@example.test' })
    await expect(auth.accessToken()).resolves.toBe('access-token')
    await expect(auth.signOut()).resolves.toBe(false)
    expect(signOut).toHaveBeenCalled()
  })
})
