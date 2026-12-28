// Checks a deployed release from the outside, without an account:
//   WEB_ORIGIN=... COGNITO_CLIENT_ID=... COGNITO_HOSTED_UI=... node scripts/optimized/smoke-test.mjs
import { setTimeout as delay } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';

const TIMEOUT = 15_000;

export async function smoke({ origin, clientId, hostedUi, fetch = globalThis.fetch }) {
  const failures = [];
  const get = (url) => fetch(url, { redirect: 'manual', signal: AbortSignal.timeout(TIMEOUT) });
  const check = async (name, run) => {
    try {
      const problem = await run();
      if (problem) failures.push(`${name}: ${problem}`);
    } catch (error) {
      failures.push(`${name}: ${error.message}`);
    }
  };
  const status = (name, path, expected) => check(name, async () => {
    const response = await get(origin + path);
    return response.status === expected ? null : `expected ${expected}, got ${response.status}`;
  });
  const redirect = (name, path, params, expected) => check(name, async () => {
    const response = await get(`${hostedUi}${path}?${new URLSearchParams({ client_id: clientId, ...params })}`);
    const location = response.headers.get('location') ?? '';
    // Print only the origin, path, and error, because the full address carries sign-in state.
    const target = URL.canParse(location) ? new URL(location) : null;
    return location.startsWith(expected) ? null
      : `redirected to ${target ? target.origin + target.pathname : 'nothing'} (${target?.searchParams.get('error') ?? response.status})`;
  });

  await check('page shell', async () => {
    const shell = await get(`${origin}/dashboard`);
    if (shell.status !== 200) return `got ${shell.status}`;
    if (shell.headers.get('cache-control') !== 'no-cache') return 'browsers may reuse an old page shell';
    if (!/script-src 'self'(;|$)/.test(shell.headers.get('content-security-policy') ?? '')) return 'other sites\' scripts are not blocked';
    const assets = [...(await shell.text()).matchAll(/(?:src|href)="(\/assets\/[^"]+)"/g)].map((match) => match[1]);
    const scripts = assets.filter((path) => path.endsWith('.js'));
    if (scripts.length === 0) return 'names no script';
    let source = '';
    for (const path of assets) {
      const asset = await get(origin + path);
      if (asset.status !== 200) return `${path} returned ${asset.status}`;
      if (/text\/html/.test(asset.headers.get('content-type') ?? '')) return `${path} is a page, not an asset`;
      if (scripts.includes(path)) source += await asset.text();
    }
    if (!source.includes(clientId)) return 'the app was built without the Cognito client ID';
    if (hostedUi && !source.includes(hostedUi)) return 'the app was built without Google sign-in';
    return null;
  });
  await status('missing asset', '/assets/not-in-this-release.js', 404);
  await status('API readiness', '/readyz', 200);
  await status('anonymous API request', '/api/v1/me', 401);
  await status('anonymous live prices', '/stream/v1/streams/AAPL', 401);
  if (hostedUi) {
    await redirect('Google sign-in', '/oauth2/authorize', {
      identity_provider: 'Google', response_type: 'code', scope: 'openid email profile', state: 'smoke',
      redirect_uri: `${origin}/auth/callback`,
      code_challenge_method: 'S256', code_challenge: 'E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM',
    }, 'https://accounts.google.com/');
    await redirect('Google sign-out', '/logout', { logout_uri: `${origin}/auth` }, `${origin}/auth`);
  }
  return failures;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const { WEB_ORIGIN: origin, COGNITO_CLIENT_ID: clientId, COGNITO_HOSTED_UI: hostedUi } = process.env;
  if (!origin || !clientId) throw new Error('WEB_ORIGIN and COGNITO_CLIENT_ID are required');
  let failures = [];
  // A restarted host needs a moment to serve traffic again.
  for (let attempt = 0; attempt < 6; attempt += 1) {
    if (attempt > 0) await delay(10_000);
    failures = await smoke({ origin, clientId, hostedUi });
    if (failures.length === 0) break;
  }
  if (failures.length > 0) {
    console.error(`${origin} failed ${failures.length} check(s):\n- ${failures.join('\n- ')}`);
    process.exit(1);
  }
  console.log(`${origin} passed every check`);
}
