import { AuthenticationDetails, CognitoAccessToken, CognitoIdToken, CognitoRefreshToken, CognitoUser, CognitoUserAttribute, CognitoUserPool, CognitoUserSession } from 'amazon-cognito-identity-js'
import { z } from 'zod'

export interface AuthUser {
  id: string
  email?: string
}

export interface AuthAdapter {
  readonly googleSignInAvailable: boolean
  /** Leaves the app for Google; the browser returns to /auth/callback. */
  startGoogleSignIn(destination: string): Promise<void>
  /** Finishes the redirect and returns the destination given at the start. */
  completeGoogleSignIn(query: URLSearchParams): Promise<string>
  getUser(): Promise<AuthUser | null>
  signOut(): Promise<boolean>
  accessToken(): Promise<string | null>
  passwordSignIn(email: string, password: string): Promise<void>
  signUp(email: string, password: string, firstName: string, lastName: string): Promise<'confirmed' | 'confirmation-required'>
  confirmSignUp(email: string, code: string): Promise<void>
  resendConfirmationCode(email: string): Promise<void>
  requestPasswordReset(email: string): Promise<void>
  confirmPasswordReset(email: string, code: string, password: string): Promise<void>
}

const GOOGLE_FLOW_KEY = 'indus:google-sign-in'
const googleFlowSchema = z.object({ state: z.string().min(1), verifier: z.string().min(1), destination: z.string() })
const tokenResponseSchema = z.object({ id_token: z.string().min(1), access_token: z.string().min(1), refresh_token: z.string().min(1) })

const base64Url = (bytes: Uint8Array) => btoa(String.fromCharCode(...bytes)).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '')
const callbackUrl = () => `${window.location.origin}/auth/callback`

class CognitoAuthAdapter implements AuthAdapter {
  private readonly pool: CognitoUserPool
  private readonly endpoint: string
  private readonly hostedUi: string | undefined

  constructor(pool: CognitoUserPool, endpoint: string, hostedUi?: string) { this.pool = pool; this.endpoint = endpoint; this.hostedUi = hostedUi }

  get googleSignInAvailable() { return Boolean(this.hostedUi) }

  async startGoogleSignIn(destination: string) {
    if (!this.hostedUi) throw new Error('Google sign-in is not configured for this environment.')
    const state = crypto.randomUUID()
    const verifier = base64Url(crypto.getRandomValues(new Uint8Array(32)))
    const challenge = base64Url(new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(verifier))))
    sessionStorage.setItem(GOOGLE_FLOW_KEY, JSON.stringify({ state, verifier, destination }))
    window.location.assign(`${this.hostedUi}/oauth2/authorize?${new URLSearchParams({
      identity_provider: 'Google', response_type: 'code', client_id: this.pool.getClientId(), redirect_uri: callbackUrl(),
      scope: 'openid email profile', state, code_challenge: challenge, code_challenge_method: 'S256',
    })}`)
  }

  async completeGoogleSignIn(query: URLSearchParams) {
    // Each attempt is single use, so take it out of storage before anything can fail.
    const stored = sessionStorage.getItem(GOOGLE_FLOW_KEY)
    sessionStorage.removeItem(GOOGLE_FLOW_KEY)
    const flow = googleFlowSchema.parse(JSON.parse(stored ?? 'null'))
    const code = query.get('code')
    if (!this.hostedUi || !code || query.get('state') !== flow.state) throw new Error('Google sign-in was not completed.')

    const response = await fetch(`${this.hostedUi}/oauth2/token`, {
      method: 'POST',
      body: new URLSearchParams({ grant_type: 'authorization_code', client_id: this.pool.getClientId(), code, redirect_uri: callbackUrl(), code_verifier: flow.verifier }),
    })
    if (!response.ok) throw new Error('Google sign-in could not be verified.')
    const tokens = tokenResponseSchema.parse(await response.json())

    // Storing the session through the Cognito client gives it the same refresh and sign-out handling as a password session.
    const idToken = new CognitoIdToken({ IdToken: tokens.id_token })
    const username = z.string().min(1).parse(idToken.payload['cognito:username'])
    new CognitoUser({ Username: username, Pool: this.pool }).setSignInUserSession(new CognitoUserSession({
      IdToken: idToken,
      AccessToken: new CognitoAccessToken({ AccessToken: tokens.access_token }),
      RefreshToken: new CognitoRefreshToken({ RefreshToken: tokens.refresh_token }),
    }))
    return flow.destination
  }

  private passwordSession(): Promise<CognitoUserSession | null> {
    const user = this.pool.getCurrentUser()
    if (!user) return Promise.resolve(null)
    return new Promise(resolve => user.getSession((error: Error | null, session: CognitoUserSession | null) => resolve(error || !session?.isValid() ? null : session)))
  }

  async getUser() {
    const session = await this.passwordSession()
    if (!session) return null
    const payload = session.getIdToken().payload as { sub?: string; email?: string }
    return { id: payload.sub ?? '', email: payload.email }
  }

  async signOut() {
    const user = this.pool.getCurrentUser()
    const refreshToken = (await this.passwordSession())?.getRefreshToken?.()?.getToken()
    // This device is signed out first, whatever Cognito answers.
    user?.signOut()
    if (refreshToken) await this.revoke(refreshToken)
    // The hosted domain keeps its own session, which would sign the next Google user in as this one.
    if (!this.hostedUi || !user?.getUsername().toLowerCase().startsWith('google_')) return false
    window.location.assign(`${this.hostedUi}/logout?${new URLSearchParams({ client_id: this.pool.getClientId(), logout_uri: `${window.location.origin}/auth` })}`)
    return true
  }

  /** Ends the session at Cognito too, so a copied refresh token stops working. */
  private async revoke(token: string) {
    try {
      await fetch(this.endpoint, {
        method: 'POST',
        headers: { 'Content-Type': 'application/x-amz-json-1.1', 'X-Amz-Target': 'AWSCognitoIdentityProviderService.RevokeToken' },
        body: JSON.stringify({ Token: token, ClientId: this.pool.getClientId() }),
        signal: AbortSignal.timeout(3_000),
      })
    } catch { /* Signing out must finish while offline; the token then expires on its own. */ }
  }

  async accessToken() { return (await this.passwordSession())?.getAccessToken().getJwtToken() ?? null }

  async passwordSignIn(email: string, password: string) {
    const user = new CognitoUser({ Username: email.trim().toLowerCase(), Pool: this.pool })
    const authentication = new AuthenticationDetails({ Username: email.trim().toLowerCase(), Password: password })
    await new Promise<void>((resolve, reject) => user.authenticateUser(authentication, {
      onSuccess: () => resolve(), onFailure: reject,
      newPasswordRequired: () => reject(new Error('A new password is required. Use account recovery to continue.')),
      mfaRequired: () => reject(new Error('Multi-factor authentication is still enabled for this account. Please try again after the Cognito configuration is updated.')),
      totpRequired: () => reject(new Error('Multi-factor authentication is still enabled for this account. Please try again after the Cognito configuration is updated.')),
      mfaSetup: () => reject(new Error('Multi-factor authentication is still enabled for this account. Please try again after the Cognito configuration is updated.')),
      selectMFAType: () => reject(new Error('Multi-factor authentication is still enabled for this account. Please try again after the Cognito configuration is updated.')),
    }))
  }

  async signUp(email: string, password: string, firstName: string, lastName: string) {
    const attributes = [new CognitoUserAttribute({ Name: 'given_name', Value: firstName }), new CognitoUserAttribute({ Name: 'family_name', Value: lastName }), new CognitoUserAttribute({ Name: 'name', Value: `${firstName} ${lastName}`.trim() })]
    return new Promise<'confirmed' | 'confirmation-required'>((resolve, reject) => this.pool.signUp(email.trim().toLowerCase(), password, attributes, [], (error, result) => error ? reject(error) : resolve(result?.userConfirmed ? 'confirmed' : 'confirmation-required')))
  }

  async confirmSignUp(email: string, code: string) {
    const user = new CognitoUser({ Username: email.trim().toLowerCase(), Pool: this.pool })
    await new Promise<void>((resolve, reject) => user.confirmRegistration(code.trim(), true, error => error ? reject(error) : resolve()))
  }

  async resendConfirmationCode(email: string) {
    const user = new CognitoUser({ Username: email.trim().toLowerCase(), Pool: this.pool })
    await new Promise<void>((resolve, reject) => user.resendConfirmationCode(error => error ? reject(error) : resolve()))
  }

  async requestPasswordReset(email: string) {
    const user = new CognitoUser({ Username: email.trim().toLowerCase(), Pool: this.pool })
    await new Promise<void>((resolve, reject) => user.forgotPassword({ onSuccess: () => resolve(), onFailure: reject, inputVerificationCode: () => resolve() }))
  }

  async confirmPasswordReset(email: string, code: string, password: string) {
    const user = new CognitoUser({ Username: email.trim().toLowerCase(), Pool: this.pool })
    await new Promise<void>((resolve, reject) => user.confirmPassword(code.trim(), password, { onSuccess: () => resolve(), onFailure: reject }))
  }
}

class UnconfiguredAuthAdapter implements AuthAdapter {
  readonly googleSignInAvailable = false
  private unavailable(): never { throw new Error('Authentication is not configured for this environment.') }
  async startGoogleSignIn() { this.unavailable() }
  async completeGoogleSignIn(): Promise<string> { return this.unavailable() }
  async getUser() { return null }
  async signOut() { return false }
  async accessToken() { return null }
  async passwordSignIn() { this.unavailable() }
  async signUp(): Promise<'confirmed' | 'confirmation-required'> { return this.unavailable() }
  async confirmSignUp() { this.unavailable() }
  async resendConfirmationCode() { this.unavailable() }
  async requestPasswordReset() { this.unavailable() }
  async confirmPasswordReset() { this.unavailable() }
}

const E2E_AUTH_KEY = 'indus:e2e-auth'
const browserStorage = () => globalThis.window?.localStorage

class E2eAuthAdapter implements AuthAdapter {
  readonly googleSignInAvailable = true
  async startGoogleSignIn(destination: string) { window.location.assign(`/auth/callback?${new URLSearchParams({ destination })}`) }
  async completeGoogleSignIn(query: URLSearchParams) { browserStorage()?.setItem(E2E_AUTH_KEY, 'true'); return query.get('destination') ?? '' }
  async getUser() { return browserStorage()?.getItem(E2E_AUTH_KEY) === 'true' ? { id: 'e2e-user', email: 'investor@example.test' } : null }
  async signOut() { browserStorage()?.removeItem(E2E_AUTH_KEY); return false }
  async accessToken() { return browserStorage()?.getItem(E2E_AUTH_KEY) === 'true' ? 'e2e-access-token' : null }
  async passwordSignIn() { browserStorage()?.setItem(E2E_AUTH_KEY, 'true') }
  async signUp() { return 'confirmation-required' as const }
  async confirmSignUp() {}
  async resendConfirmationCode() {}
  async requestPasswordReset() {}
  async confirmPasswordReset() {}
}

export function createAuthAdapter(): AuthAdapter {
  if (import.meta.env.VITE_E2E_AUTH === 'true') return new E2eAuthAdapter()

  const authority = import.meta.env.VITE_COGNITO_AUTHORITY
  const clientId = import.meta.env.VITE_COGNITO_CLIENT_ID
  if (!authority || !clientId || !globalThis.window) return new UnconfiguredAuthAdapter()

  const userPoolId = new URL(authority).pathname.replace(/^\//, '')
  const pool = new CognitoUserPool({ UserPoolId: userPoolId, ClientId: clientId })
  return new CognitoAuthAdapter(pool, `${new URL(authority).origin}/`, import.meta.env.VITE_COGNITO_HOSTED_UI || undefined)
}
