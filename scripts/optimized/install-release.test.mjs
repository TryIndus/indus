import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const installer = readFileSync(fileURLToPath(new URL('install-release.sh', import.meta.url)), 'utf8');

// The installer writes to fixed host paths, so its checks are run on their own here.
function shellFunction(name) {
  const source = installer.match(new RegExp(`^${name}\\(\\) \\{\\n[\\s\\S]*?^\\}$`, 'm'))?.[0];
  assert.ok(source, `${name} is defined`);
  return source;
}

function runningServices(states) {
  const cases = Object.entries(states).map(([service, state]) => `${service}) echo '${state}' ;;`).join('\n');
  return execFileSync('bash', ['-euo', 'pipefail', '-c', `
    release_dir=/release
    docker() {
      if [[ "$1" == compose ]]; then echo "\${@: -1}"; return; fi
      case "\${@: -1}" in
        ${cases}
      esac
    }
    ${shellFunction('running_services')}
    running_services`], { encoding: 'utf8' }).trim();
}

const healthy = Object.fromEntries(['valkey', 'platform-api', 'sidekiq', 'platform-outbox', 'market-data', 'web-proxy'].map((name) => [name, 'running 0']));

test('a release needs every service running, not only the web proxy', () => {
  assert.match(runningServices(healthy), /sidekiq running 0/);
  for (const service of Object.keys(healthy)) {
    assert.equal(runningServices({ ...healthy, [service]: 'restarting 3' }), '', service);
  }
});

test('a release needs a passing health check where a service has one', () => {
  assert.match(runningServices({ ...healthy, 'market-data': 'running 0 healthy' }), /market-data running 0 healthy/);
  for (const health of ['starting', 'unhealthy']) {
    assert.equal(runningServices({ ...healthy, 'market-data': `running 0 ${health}` }), '', health);
  }
});

test('a worker that restarted between two checks is not the same as a stable one', () => {
  assert.notEqual(runningServices(healthy), runningServices({ ...healthy, sidekiq: 'running 1' }));
});

test('the live price service must expect the same Cognito client as the API', (t) => {
  const directory = mkdtempSync(join(tmpdir(), 'indus-installer-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const check = (api, market) => {
    writeFileSync(join(directory, 'platform-api.env'), api);
    writeFileSync(join(directory, 'market-data.env'), market);
    return spawnSync('bash', ['-euo', 'pipefail', '-c', `${shellFunction('check_cognito_client')}\ncheck_cognito_client "$1"`, 'bash', directory], { encoding: 'utf8' });
  };
  assert.equal(check('A=1\nCOGNITO_CLIENT_ID=client\n', 'MARKET_JWT_AUDIENCE="client"\n').status, 0);
  const mismatch = check('COGNITO_CLIENT_ID=client\n', 'MARKET_JWT_AUDIENCE=another-client\n');
  assert.equal(mismatch.status, 1);
  assert.doesNotMatch(mismatch.stderr, /another-client/);
  assert.equal(check('A=1\n', 'B=1\n').status, 1);
});

test('a failed release keeps a market-data image that has already migrated the database', (t) => {
  const directory = mkdtempSync(join(tmpdir(), 'indus-installer-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const restore = (health) => {
    writeFileSync(join(directory, 'release.env'), 'WEB_IMAGE=r/web@sha256:new\nMARKET_DATA_IMAGE=r/market@sha256:new\n');
    writeFileSync(join(directory, 'previous-release.env'), 'WEB_IMAGE=r/web@sha256:old\nMARKET_DATA_IMAGE=r/market@sha256:old\n');
    execFileSync('bash', ['-euo', 'pipefail', '-c', `
      docker() { if [[ "$1" == compose ]]; then echo id; else echo '${health}'; fi; }
      ${shellFunction('restore_previous_release')}
      restore_previous_release "$1"`, 'bash', directory], { stdio: 'pipe' });
    return readFileSync(join(directory, 'release.env'), 'utf8');
  };
  assert.equal(restore('healthy'), 'WEB_IMAGE=r/web@sha256:old\nMARKET_DATA_IMAGE=r/market@sha256:new\n');
  for (const health of ['starting', 'unhealthy', '']) {
    assert.equal(restore(health), 'WEB_IMAGE=r/web@sha256:old\nMARKET_DATA_IMAGE=r/market@sha256:old\n');
  }
});

test('only images that neither the current nor the previous release uses are removed', (t) => {
  const directory = mkdtempSync(join(tmpdir(), 'indus-installer-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const removed = () => execFileSync('bash', ['-euo', 'pipefail', '-c', `
    docker() {
      case "$1 $2" in
        'image inspect') case "\${@: -1}" in *:new) echo id-new ;; *:old) echo id-old ;; *) return 1 ;; esac ;;
        'image ls') printf '%s\\n' 'id-new r/indus-optimized/web' 'id-old r/indus-optimized/web' 'id-older r/indus-optimized/web' 'id-other valkey/valkey' ;;
        'image rm') echo "$3" >&2; return 1 ;;
      esac
    }
    ${shellFunction('remove_old_images').replace('>/dev/null 2>&1', '2>&1')}
    remove_old_images "$1"`, 'bash', directory], { encoding: 'utf8' }).trim();
  assert.equal(removed(), '', 'nothing is removed without a known release');
  writeFileSync(join(directory, 'release.env'), 'WEB_IMAGE=r/indus-optimized/web:new\n');
  writeFileSync(join(directory, 'previous-release.env'), 'WEB_IMAGE=r/indus-optimized/web:old\nMARKET_DATA_IMAGE=r/indus-optimized/market-data:gone\n');
  assert.equal(removed(), 'id-older');
});

test('the deploy step sends every host file that a release installs', () => {
  const workflow = readFileSync(fileURLToPath(new URL('../../.github/workflows/optimized-application.yml', import.meta.url)), 'utf8');
  const step = workflow.split(/^      - /m).find((candidate) => candidate.includes('indus-optimized-reviewed-release'));
  const sent = [...step.matchAll(/echo '\$(\w+_b64)' \| base64 -d \| sudo tee \/opt\/indus-optimized\/([\w.-]+)/g)];
  for (const [, variable] of sent) assert.match(step, new RegExp(`^\\s+${variable}="\\$\\(base64 < `, 'm'), variable);
  const files = sent.map(([, , file]) => file);
  const units = [...installer.matchAll(/\$release_dir\/([\w-]+\.(?:service|timer))/g)].map(([, file]) => file);
  for (const file of [...units, 'report-health.sh', 'compose.yaml', 'release.env']) assert.ok(files.includes(file), file);
});
