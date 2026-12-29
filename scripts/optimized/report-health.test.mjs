import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const reporter = fileURLToPath(new URL('../../infra/optimized/runtime/report-health.sh', import.meta.url));

/** Runs the reporter with stand-ins for curl, docker and aws, and returns what it would send. */
function report(t, { site = 0, metrics }) {
  const directory = mkdtempSync(join(tmpdir(), 'indus-report-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const command = (name, body) => {
    writeFileSync(join(directory, name), `#!/bin/sh\n${body}\n`);
    chmodSync(join(directory, name), 0o755);
  };
  writeFileSync(join(directory, 'release.env'), 'INDUS_HOSTNAME=indus.example\n');
  writeFileSync(join(directory, 'metrics'), metrics ?? '');
  command('curl', `echo "$@" > ${directory}/curl.txt; exit ${site}`);
  command('timeout', 'shift; exec "$@"');
  command('docker', metrics === undefined ? 'exit 1' : `cat ${directory}/metrics`);
  command('aws', `for last; do :; done; printf '%s' "$last" > ${directory}/sent.json; echo "$@" > ${directory}/aws.txt`);
  execFileSync('bash', [reporter], {
    env: { PATH: `${directory}:${process.env.PATH}`, RELEASE_DIR: directory, AWS_REGION: 'us-east-1' }, stdio: 'pipe',
  });
  const sent = JSON.parse(readFileSync(join(directory, 'sent.json'), 'utf8'));
  assert.match(readFileSync(join(directory, 'aws.txt'), 'utf8'), /--namespace Indus\/Optimized/);
  assert.match(readFileSync(join(directory, 'curl.txt'), 'utf8'), /https:\/\/indus\.example\/readyz/);
  return Object.fromEntries(sent.map(({ MetricName, Value }) => [MetricName, Value]));
}

const now = () => Math.floor(Date.now() / 1000);

test('a working system reports a recent price and nothing down', (t) => {
  const sent = report(t, { metrics: `# HELP market_feeds_disconnected x\nmarket_feeds_disconnected 0\nmarket_last_stored_timestamp_seconds ${now() - 3}\n` });
  assert.ok(sent.PriceAge >= 3 && sent.PriceAge < 30, String(sent.PriceAge));
  assert.equal(sent.PriceFeedsDisconnected, 0);
  assert.equal(sent.SiteDown, 0);
});

test('old prices, a lost feed and a failing site are all reported', (t) => {
  const sent = report(t, { site: 22, metrics: `market_feeds_disconnected 1\nmarket_last_stored_timestamp_seconds ${now() - 1200}\n` });
  assert.ok(sent.PriceAge >= 1200);
  assert.equal(sent.PriceFeedsDisconnected, 1);
  assert.equal(sent.SiteDown, 1);
});

test('an unreachable price service leaves its readings out, which raises the alarm', (t) => {
  assert.deepEqual(report(t, {}), { SiteDown: 0 });
});

test('a clock that is slightly behind never sends a negative age', (t) => {
  assert.equal(report(t, { metrics: `market_last_stored_timestamp_seconds ${now() + 30}\n` }).PriceAge, 0);
});
