import assert from 'node:assert/strict';
import { test } from 'node:test';
import { smoke } from './smoke-test.mjs';

const origin = 'https://indus.test';
const hostedUi = 'https://indus.auth.us-east-1.amazoncognito.com';
const clientId = 'exampleclient';
const policy = "default-src 'self'; script-src 'self'; object-src 'none'";

function site(overrides = {}) {
  const pages = {
    '/dashboard': [200, { 'cache-control': 'no-cache', 'content-security-policy': policy }, '<link href="/assets/index-a.css"><script src="/assets/index-a.js"></script>'],
    '/assets/index-a.js': [200, { 'content-type': 'text/javascript' }, `"${clientId}";"${hostedUi}"`],
    '/assets/index-a.css': [200, { 'content-type': 'text/css' }, ''],
    '/assets/not-in-this-release.js': [404, {}, ''],
    '/readyz': [200, {}, ''],
    '/api/v1/me': [401, {}, ''],
    '/stream/v1/streams/AAPL': [401, {}, ''],
    '/oauth2/authorize': [302, { location: 'https://accounts.google.com/o/oauth2/v2/auth' }, null],
    '/logout': [302, { location: `${origin}/auth` }, null],
    ...overrides,
  };
  return async (url) => {
    const [status, headers, body] = pages[new URL(url).pathname];
    return new Response(body, { status, headers });
  };
}

test('a healthy release passes', async () => {
  assert.deepEqual(await smoke({ origin, clientId, hostedUi, fetch: site() }), []);
});

test('a release without Google sign-in configured skips the Google checks', async () => {
  const fetch = site({ '/oauth2/authorize': [500, {}, ''], '/logout': [500, {}, ''] });
  assert.deepEqual(await smoke({ origin, clientId, hostedUi: '', fetch }), []);
});

for (const [name, overrides, expected] of [
  ['a page shell browsers may keep', { '/dashboard': [200, {}, '<script src="/assets/index-a.js"></script>'] }, /old page shell/],
  ['a page without a content security policy', { '/dashboard': [200, { 'cache-control': 'no-cache' }, '<script src="/assets/index-a.js"></script>'] }, /not blocked/],
  ['a page shell naming a deleted script', { '/assets/index-a.js': [404, {}, ''] }, /index-a\.js returned 404/],
  ['a deleted script answered with a page', { '/assets/index-a.js': [200, { 'content-type': 'text/html' }, ''] }, /not an asset/],
  ['a missing asset answered with a page', { '/assets/not-in-this-release.js': [200, {}, ''] }, /expected 404/],
  ['an app built without Google sign-in', { '/assets/index-a.js': [200, {}, `"${clientId}"`] }, /without Google/],
  ['an API that is down', { '/readyz': [502, {}, ''] }, /API readiness/],
  ['live prices that are down', { '/stream/v1/streams/AAPL': [502, {}, ''] }, /live prices/],
  ['a sign-in address Cognito does not allow', { '/oauth2/authorize': [302, { location: `${hostedUi}/error?error=redirect_mismatch` }, null] }, /redirect_mismatch/],
  ['a sign-out address Cognito does not allow', { '/logout': [302, { location: `${hostedUi}/login` }, null] }, /Google sign-out/],
]) {
  test(`${name} fails the release`, async () => {
    const failures = await smoke({ origin, clientId, hostedUi, fetch: site(overrides) });
    assert.equal(failures.length, 1, failures.join('\n'));
    assert.match(failures[0], expected);
  });
}
