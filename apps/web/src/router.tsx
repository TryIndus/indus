import { createRootRouteWithContext, createRoute, createRouter, Outlet, redirect } from '@tanstack/react-router'
import type { RouterHistory } from '@tanstack/react-router'
import type { AppContext } from './lib/context'
import { AppShell } from './components/AppShell'
import { CompanyPage } from './CompanyPage'
import { CryptoPage, DashboardPage, FavoritesPage, PortfoliosPage, ReportPage, ReportsPage, SearchPage, SettingsPage } from './pages'
import { AuthPage } from './components/AuthPage'
import { LandingPage } from './components/LandingPage'
import { PrivacyPage } from './components/PrivacyPage'
import { safeRedirect } from './lib/redirect'

const rootRoute = createRootRouteWithContext<AppContext>()({ component: Outlet, notFoundComponent: () => <main className="grid min-h-screen place-items-center p-6 text-center"><div><p className="eyebrow">404</p><h1 className="mt-2 text-3xl font-semibold">Page not found</h1><a href="/dashboard" className="mt-5 inline-block text-primary">Return to dashboard</a></div></main> })
const authRoute = createRoute({ getParentRoute: () => rootRoute, path: '/auth', component: AuthPage, validateSearch: (search: Record<string, unknown>): { redirect?: string; error?: 'google' } => ({ ...(typeof search.redirect === 'string' && { redirect: search.redirect }), ...(search.error === 'google' && { error: 'google' as const }) }), beforeLoad: async ({ context, search }) => { if (await context.auth.getUser()) throw redirect({ href: safeRedirect(search.redirect), replace: true }) } })
const googleCallbackRoute = createRoute({
  getParentRoute: () => rootRoute, path: '/auth/callback', pendingMs: 0,
  pendingComponent: () => <main className="grid min-h-screen place-items-center p-6"><p role="status">Signing you in...</p></main>,
  beforeLoad: async ({ context, location }) => {
    let destination: string
    try { destination = await context.auth.completeGoogleSignIn(new URLSearchParams(location.searchStr)) }
    catch { throw redirect({ to: '/auth', search: { error: 'google' }, replace: true }) }
    context.queryClient.clear()
    throw redirect({ href: safeRedirect(destination), replace: true })
  },
})
const protectedRoute = createRoute({ getParentRoute: () => rootRoute, id: '_protected', component: AppShell, beforeLoad: async ({ context, location }) => { if (!(await context.auth.getUser())) throw redirect({ to: '/auth', search: { redirect: location.href } }) } })
const dashboard = createRoute({ getParentRoute: () => protectedRoute, path: '/dashboard', component: DashboardPage })
const search = createRoute({ getParentRoute: () => protectedRoute, path: '/search', component: SearchPage })
const company = createRoute({ getParentRoute: () => protectedRoute, path: '/company/$symbol', component: CompanyPage })
const crypto = createRoute({ getParentRoute: () => protectedRoute, path: '/crypto', component: CryptoPage })
const favorites = createRoute({ getParentRoute: () => protectedRoute, path: '/favorites', component: FavoritesPage })
const portfolios = createRoute({ getParentRoute: () => protectedRoute, path: '/portfolios', component: PortfoliosPage })
const reports = createRoute({ getParentRoute: () => protectedRoute, path: '/reports', component: ReportsPage })
const report = createRoute({ getParentRoute: () => protectedRoute, path: '/reports/$reportId', component: ReportPage })
const settings = createRoute({ getParentRoute: () => protectedRoute, path: '/settings', component: SettingsPage })
const index = createRoute({ getParentRoute: () => rootRoute, path: '/', component: LandingPage })
const privacy = createRoute({ getParentRoute: () => rootRoute, path: '/privacy', component: PrivacyPage })
const routeTree = rootRoute.addChildren([index, privacy, authRoute, googleCallbackRoute, protectedRoute.addChildren([dashboard, search, company, crypto, favorites, portfolios, reports, report, settings])])

export function makeRouter(context: AppContext, history?: RouterHistory) { return createRouter({ routeTree, context, history, defaultPreload: 'intent', scrollRestoration: true }) }
declare module '@tanstack/react-router' { interface Register { router: ReturnType<typeof makeRouter> } }
