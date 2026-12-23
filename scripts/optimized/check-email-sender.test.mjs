import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { chmodSync, mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';

const script = new URL('./check-email-sender.sh', import.meta.url).pathname;
const pool = (before, after) => ({ address: 'aws_cognito_user_pool.this', change: { before: sender(before), after: sender(after) } });
const sender = (account) => ({ email_configuration: account ? [{ email_sending_account: account }] : [] });

function check(changes, { access = 'True', dkim = 'Success', mailFrom = 'Success' } = {}) {
  const directory = mkdtempSync(join(tmpdir(), 'email-sender-'));
  const plan = join(directory, 'plan.json');
  writeFileSync(plan, JSON.stringify({ resource_changes: changes }));
  const aws = join(directory, 'aws');
  writeFileSync(aws, `#!/bin/sh\ncase "$2" in\n  get-account) echo ${access};;\n  *dkim*) echo ${dkim};;\n  *) echo ${mailFrom};;\nesac\n`);
  chmodSync(aws, 0o755);
  return spawnSync('bash', [script, plan], { encoding: 'utf8', env: { ...process.env, AWS_REGION: 'us-east-1', PATH: `${directory}:${process.env.PATH}` } });
}

test('allows plans that keep or restore the default sender without SES access', () => {
  assert.equal(check([pool(null, null)], { access: 'False' }).status, 0);
  assert.equal(check([pool('DEVELOPER', null)], { access: 'False' }).status, 0);
});

test('does not block unrelated applies after the switch', () => {
  assert.equal(check([pool('DEVELOPER', 'DEVELOPER')], { dkim: 'TemporaryFailure' }).status, 0);
});

test('switches only when production access, DKIM, and MAIL FROM are ready', () => {
  assert.equal(check([pool(null, 'DEVELOPER')]).status, 0);
  for (const state of [{ access: 'False' }, { dkim: 'Pending' }, { mailFrom: 'None' }]) {
    const result = check([pool(null, 'DEVELOPER')], state);
    assert.equal(result.status, 1);
    assert.match(result.stderr, /required before switching/);
  }
});

test('fails closed when the user pool is missing or the sender is unknown', () => {
  assert.notEqual(check([]).status, 0);
  assert.notEqual(check([pool(null, 'OTHER')]).status, 0);
});
