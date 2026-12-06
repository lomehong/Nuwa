import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const subject = new URL('./agent-ssh-oracle.mjs', import.meta.url);
// This host's calibrated source repository; other machines skip the
// integration check instead of inventing a fixture with different behavior.
const SOURCE = process.env.NUWA_CALIBRATION_SOURCE ?? 'F:/Development/Code/nodejs/agent-ssh';

test('a pinned dependency digest accepts exactly the observed content', async () => {
  const { enforceDependencyDigest } = await import(subject);
  const digest = 'a'.repeat(64);
  const result = { status: 'pass', dependency_files_sha256: digest };
  assert.equal(enforceDependencyDigest(result, digest).status, 'pass');
});

test('dependency changes are infrastructure failures, never red or green proof', async () => {
  const { enforceDependencyDigest } = await import(subject);
  for (const status of ['pass', 'defect_reproduced']) {
    const result = enforceDependencyDigest({ status, dependency_files_sha256: 'a'.repeat(64) }, 'b'.repeat(64));
    assert.equal(result.status, 'environment_blocked');
    assert.equal(result.reason, 'dependency_digest_mismatch');
  }
});

test('invalid pins and missing observed digests fail closed', async () => {
  const { enforceDependencyDigest } = await import(subject);
  for (const expected of ['', 'not-a-digest', 'a'.repeat(64)]) {
    assert.equal(enforceDependencyDigest({ status: 'pass' }, expected).status, 'environment_blocked');
  }
});

test('calibration without a pin still preserves setup and check failures', async () => {
  const { enforceDependencyDigest } = await import(subject);
  const result = { status: 'oracle_failure', reason: 'positive_control_failed' };
  assert.deepEqual(enforceDependencyDigest(result, undefined), result);
});

test('a pinned run keeps the real setup failure visible instead of masking it', async () => {
  const { enforceDependencyDigest } = await import(subject);
  const blocked = { status: 'environment_blocked', reason: 'setup_exception' };
  assert.deepEqual(enforceDependencyDigest(blocked, 'a'.repeat(64)), blocked);
});

test('a pinned green or red without observed dependency bytes cannot stand', async () => {
  const { enforceDependencyDigest } = await import(subject);
  for (const status of ['pass', 'defect_reproduced']) {
    const result = enforceDependencyDigest({ status }, 'a'.repeat(64));
    assert.equal(result.status, 'environment_blocked');
    assert.equal(result.reason, 'dependency_digest_unavailable');
  }
});

test('oracle stored inside the candidate root still loads the case module', async (t) => {
  if (!existsSync(SOURCE)) return t.skip('calibrated source repository is unavailable');
  const { prepare } = await import(new URL('./calibrate-agent-ssh.mjs', import.meta.url));
  const dir = mkdtempSync(join(tmpdir(), 'nuwa-oracle-in-root-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const pack = join(dir, 'fixture');
  prepare({ mode: 'prepare', source: SOURCE, case: 'profile-unicode', output: pack });
  const root = join(pack, 'repo');
  mkdirSync(join(root, '.nuwa-benchmark'));
  copyFileSync(fileURLToPath(subject), join(root, '.nuwa-benchmark', 'oracle.mjs'));
  mkdirSync(join(pack, 'scratch'));
  const run = spawnSync(process.execPath, [
    join(root, '.nuwa-benchmark', 'oracle.mjs'),
    '--case', 'profile-unicode', '--root', root,
    '--dependencies', SOURCE, '--scratch', join(pack, 'scratch'),
  ], { encoding: 'utf8', timeout: 60_000 });
  const evidence = JSON.parse(run.stdout);
  // The base fixture carries the historical defect: red, never "blocked".
  assert.equal(evidence.status, 'defect_reproduced', run.stdout);
  assert.equal(run.status, 1);
});
