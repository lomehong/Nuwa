import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs, { cpSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, writeFileSync, existsSync, symlinkSync } from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join, parse } from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';

const runner = fileURLToPath(new URL('./calibrate-agent-ssh.mjs', import.meta.url));
const oracle = fileURLToPath(new URL('./agent-ssh-oracle.mjs', import.meta.url));

function invoke(script, args) {
  return spawnSync(process.execPath, [script, ...args], {
    encoding: 'utf8', timeout: 10_000,
    env: { ...process.env, NODE_OPTIONS: '', NODE_PATH: '' },
  });
}

function temporary(t) {
  const dir = mkdtempSync(join(tmpdir(), 'nuwa-calibration-test-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

test('help documents an explicit source and new output without running a case', () => {
  const result = invoke(runner, ['--help']);
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /--source/);
  assert.match(result.stdout, /--output/);
});

test('missing arguments fail before opening a business database', () => {
  const result = invoke(runner, []);
  assert.equal(result.status, 2, result.stderr);
  assert.match(result.stderr, /usage:/);
});

test('an existing output is never truncated, even when the source is invalid', (t) => {
  const dir = temporary(t);
  const output = join(dir, 'evidence.json');
  writeFileSync(output, 'keep this evidence');
  const result = invoke(runner, ['--source', join(dir, 'missing'), '--output', output]);
  assert.equal(result.status, 2, result.stderr);
  assert.equal(readFileSync(output, 'utf8'), 'keep this evidence');
});

test('a missing source produces a blocked report, not a reproduced defect', (t) => {
  const dir = temporary(t);
  const output = join(dir, 'evidence.json');
  const result = invoke(runner, ['--source', join(dir, 'missing'), '--output', output]);
  assert.equal(result.status, 2, result.stderr);
  assert.equal(existsSync(output), true);
  const report = JSON.parse(readFileSync(output, 'utf8'));
  assert.equal(report.purpose, 'historical_oracle_calibration');
  assert.equal(report.status, 'blocked');
  assert.equal(report.model_execution, 'not_run');
  assert.deepEqual(report.results, []);
  assert.equal(report.error.stage, 'source');
});

test('an unknown oracle case is a setup error, never a red baseline', (t) => {
  const dir = temporary(t);
  const result = invoke(oracle, [
    '--case', 'unknown', '--root', dir, '--dependencies', dir, '--scratch', dir,
  ]);
  assert.equal(result.status, 2, result.stderr);
  const report = JSON.parse(result.stdout);
  assert.equal(report.status, 'environment_blocked');
  assert.equal(report.reason, 'unknown_case');
});

test('an unavailable oracle dependency is not a defect reproduction', (t) => {
  const dir = temporary(t);
  for (const name of ['root', 'dependencies', 'scratch']) mkdirSync(join(dir, name));
  writeFileSync(join(dir, 'root', 'package-lock.json'), JSON.stringify({ packages: {} }));
  const result = invoke(oracle, [
    '--case', 'profile-unicode', '--root', join(dir, 'root'),
    '--dependencies', join(dir, 'dependencies'), '--scratch', join(dir, 'scratch'),
  ]);
  assert.equal(result.status, 2, result.stderr);
  const report = JSON.parse(result.stdout);
  assert.equal(report.status, 'environment_blocked');
  assert.equal(report.reason, 'setup_exception');
  assert.deepEqual(report.checks, []);
});

test('prepare help describes a directory and a single selected case', () => {
  const result = invoke(runner, ['prepare', '--help']);
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /prepare --source/);
  assert.match(result.stdout, /--case/);
  assert.match(result.stdout, /NEW directory/);
});

test('prepare parses case identifiers without resolving them as paths', async () => {
  const { parseOptions, CASES } = await import(new URL('./calibrate-agent-ssh.mjs', import.meta.url));
  assert.equal(typeof parseOptions, 'function');
  for (const [id, file] of [
    ['profile-unicode', 'src/config/profiles-edit.ts'],
    ['audit-timestamp', 'src/audit/query.ts'],
    ['sftp-premature-eof', 'src/ssh/sftp.ts'],
  ]) {
    const options = parseOptions(['prepare', '--source', tmpdir(), '--case', id, '--output', join(tmpdir(), 'new')]);
    assert.equal(options.mode, 'prepare');
    assert.equal(options.case, id);
    assert.equal(CASES.find((fixture) => fixture.id === id).file, file);
  }
});

test('prepare refuses missing, duplicate, or extra arguments', () => {
  for (const args of [[], ['--source', 'x', '--output', 'y'],
    ['--source', 'x', '--case', 'profile-unicode', '--output', 'y', '--case', 'audit-timestamp'],
    ['--source', 'x', '--case', 'profile-unicode', '--output', 'y', '--extra', 'z'],
    ['--source', 'x', '--case', 'profile-unicode', '--output']]) {
    const result = invoke(runner, ['prepare', ...args]);
    assert.equal(result.status, 2);
    assert.match(result.stderr, /usage:.*prepare/);
    assert.equal(result.stdout, '');
  }
});

function invokePrepare(source, output, caseId = 'profile-unicode') {
  return invoke(runner, ['prepare', '--source', source, '--case', caseId, '--output', output]);
}

test('prepare rejects unknown cases before creating output', (t) => {
  const dir = temporary(t);
  const output = join(dir, 'new');
  const result = invokePrepare(join(dir, 'missing'), output, 'unknown');
  assert.equal(result.status, 2);
  assert.equal(result.stderr.trim(), 'prepare refused: unknown_case');
  assert.equal(result.stdout, '');
  assert.equal(existsSync(output), false);
});

test('prepare never overwrites an existing file or directory', (t) => {
  const dir = temporary(t);
  const file = join(dir, 'existing.txt');
  const output = join(dir, 'existing');
  mkdirSync(output);
  writeFileSync(file, 'keep file');
  writeFileSync(join(output, 'manifest.json'), 'keep directory');
  for (const path of [file, output]) {
    const result = invokePrepare(join(dir, 'missing'), path);
    assert.equal(result.status, 2);
    assert.equal(result.stderr.trim(), 'prepare refused: output_already_exists');
    assert.equal(result.stdout, '');
  }
  assert.equal(readFileSync(file, 'utf8'), 'keep file');
  assert.equal(readFileSync(join(output, 'manifest.json'), 'utf8'), 'keep directory');
});

test('prepare refuses output inside source before writing there', (t) => {
  const source = temporary(t);
  const output = join(source, 'new');
  const result = invokePrepare(source, output);
  assert.equal(result.status, 2);
  assert.equal(result.stderr.trim(), 'prepare refused: output_must_be_outside_source');
  assert.equal(existsSync(output), false);
});

test('prepare fails safely for a missing source without a success manifest', (t) => {
  const dir = temporary(t);
  const output = join(dir, 'new');
  const result = invokePrepare(join(dir, 'private-source-name'), output);
  assert.equal(result.status, 2);
  assert.equal(result.stderr.trim(), 'prepare refused: source_unavailable');
  assert.equal(result.stdout, '');
  assert.equal(existsSync(join(output, 'manifest.json')), false);
});

test('prepare requires an existing output parent', (t) => {
  const dir = temporary(t);
  const result = invokePrepare(dir, join(dir, 'missing-parent', 'new'));
  assert.equal(result.status, 2);
  assert.equal(result.stderr.trim(), 'prepare refused: output_parent_unavailable');
  assert.equal(existsSync(join(dir, 'missing-parent')), false);
});

function observation(status, checks) {
  return {
    status: status === 'pass' ? 0 : 1,
    stdout: JSON.stringify({
      case: 'profile-unicode', status, checks,
      source_files: [{ path: 'src/config/profiles-edit.ts', sha256: '0'.repeat(64) }],
      dependency_files_sha256: '1'.repeat(64),
    }),
  };
}

const profileChecks = [
  { id: 'ascii_roundtrip', role: 'control', passed: true },
  { id: 'reject_separator', role: 'control', passed: true },
  { id: 'accept_unicode', role: 'target', passed: true },
  { id: 'unicode_roundtrip', role: 'target', passed: true },
];

test('nonzero process exits without oracle evidence cannot count as a red baseline', async () => {
  const { classifyObservation } = await import(new URL('./calibrate-agent-ssh.mjs', import.meta.url));
  for (const processResult of [
    { status: 1, stdout: '' },
    { status: 1, stdout: 'SyntaxError: missing module' },
    { status: null, signal: 'SIGTERM', stdout: '' },
    { status: 0, stdout: JSON.stringify({ status: 'pass', checks: [] }) },
  ]) {
    const result = classifyObservation(processResult, 'profile-unicode');
    assert.notEqual(result.status, 'defect_reproduced');
    assert.notEqual(result.status, 'pass');
  }
});

test('a declared pass requires every fixed check and matching exit status', async () => {
  const { classifyObservation } = await import(new URL('./calibrate-agent-ssh.mjs', import.meta.url));
  assert.equal(classifyObservation(observation('pass', profileChecks), 'profile-unicode').status, 'pass');
  assert.equal(classifyObservation(observation('pass', profileChecks.slice(1)), 'profile-unicode').status, 'oracle_failure');
  const wrongExit = observation('pass', profileChecks);
  wrongExit.status = 1;
  assert.equal(classifyObservation(wrongExit, 'profile-unicode').status, 'oracle_failure');
});

test('broken positive controls do not count as evidence of the target defect', async () => {
  const { classifyObservation } = await import(new URL('./calibrate-agent-ssh.mjs', import.meta.url));
  const checks = profileChecks.map((check) => ({ ...check, passed: check.id !== 'ascii_roundtrip' }));
  assert.equal(classifyObservation(observation('defect_reproduced', checks), 'profile-unicode').status, 'oracle_failure');
});

test('calibration requires a reproduced baseline and passing reference, not two green runs', async () => {
  const { classifyPair } = await import(new URL('./calibrate-agent-ssh.mjs', import.meta.url));
  assert.equal(classifyPair({ status: 'defect_reproduced' }, { status: 'pass' }).status, 'calibrated');
  assert.equal(classifyPair({ status: 'pass' }, { status: 'pass' }).reason, 'baseline_not_reproduced');
  assert.equal(classifyPair({ status: 'defect_reproduced' }, { status: 'defect_reproduced' }).reason, 'reference_fix_failed');
  assert.equal(classifyPair({ status: 'environment_blocked' }, { status: 'pass' }).status, 'blocked');
});

test('a passing check list without execution provenance is not accepted', async () => {
  const { classifyObservation } = await import(new URL('./calibrate-agent-ssh.mjs', import.meta.url));
  for (const missing of ['source_files', 'dependency_files_sha256']) {
    const child = observation('pass', profileChecks);
    const evidence = JSON.parse(child.stdout);
    delete evidence[missing];
    child.stdout = JSON.stringify(evidence);
    assert.equal(classifyObservation(child, 'profile-unicode').status, 'oracle_failure');
  }
});

test('Git tree entries reject links, traversal, Git metadata and case aliases', async () => {
  const { treeEntries } = await import(new URL('./calibrate-agent-ssh.mjs', import.meta.url));
  const oid = 'a'.repeat(40);
  for (const entry of [
    `120000 blob ${oid}\tlink\0`, `160000 commit ${oid}\tmodule\0`,
    `100644 blob ${oid}\t../escape\0`, `100644 blob ${oid}\t.git/config\0`,
    `100644 blob ${oid}\tC:/escape\0`, `100644 blob ${oid}\ta\\b\0`,
    `100644 blob ${oid}\tCase.ts\0` + `100644 blob ${oid}\tcase.ts\0`,
  ]) assert.throws(() => treeEntries(Buffer.from(entry)), /unsafe_snapshot_entry/);
  assert.deepEqual(treeEntries(Buffer.from(`100644 blob ${oid}\tsrc/main.ts\0`)), [
    { mode: '100644', oid, path: 'src/main.ts' },
  ]);
});

test('child environments exclude credentials and execution redirection', async () => {
  const { isolatedEnvironment } = await import(new URL('./calibrate-agent-ssh.mjs', import.meta.url));
  const hostile = {
    NUWA_GITHUB_TOKEN: 'synthetic-secret', ANTHROPIC_API_KEY: 'synthetic-secret',
    AGENT_SSH_TOKEN: 'synthetic-secret', NODE_OPTIONS: '--require unsafe',
    NODE_PATH: 'unsafe', GIT_DIR: 'unsafe', SSH_AUTH_SOCK: 'unsafe', HTTP_PROXY: 'unsafe',
  };
  const previous = Object.fromEntries(Object.keys(hostile).map((key) => [key, process.env[key]]));
  try {
    Object.assign(process.env, hostile);
    const env = isolatedEnvironment('/fixture');
    for (const key of Object.keys(hostile)) assert.equal(Object.hasOwn(env, key), false, key);
    assert.equal(env.SSH_MCP_DISABLE_MAIN, '1');
    assert.equal(env.HOME, join('/fixture', 'home'));
  } finally {
    for (const [key, value] of Object.entries(previous)) {
      if (value === undefined) delete process.env[key]; else process.env[key] = value;
    }
  }
});

test('output inside the source is refused before creating a file', (t) => {
  const dir = temporary(t);
  const output = join(dir, 'must-not-exist.json');
  const result = invoke(runner, ['--source', dir, '--output', output]);
  assert.equal(result.status, 2);
  assert.equal(existsSync(output), false);
});

test('filesystem-root output paths retain their complete file name', async () => {
  const { resolveOutputPath } = await import(new URL('./calibrate-agent-ssh.mjs', import.meta.url));
  const root = realpathSync(parse(tmpdir()).root);
  assert.equal(resolveOutputPath(join(root, 'evidence.json')), join(root, 'evidence.json'));
});

function fixtureGit(repo, args, input) {
  const result = spawnSync('git', ['-C', repo, ...args], {
    input, encoding: 'utf8', timeout: 10_000,
    env: { ...process.env, GIT_AUTHOR_NAME: 'fixture', GIT_AUTHOR_EMAIL: 'fixture@example.invalid',
      GIT_COMMITTER_NAME: 'fixture', GIT_COMMITTER_EMAIL: 'fixture@example.invalid' },
  });
  assert.equal(result.status, 0, result.stderr);
  return result.stdout.trim();
}

const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex');

function directoryHashes(root) {
  const hashes = {};
  function visit(dir, prefix = '') {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const name = prefix + entry.name;
      if (entry.isDirectory()) visit(join(dir, entry.name), name + '/');
      else hashes[name] = sha256(readFileSync(join(dir, entry.name)));
    }
  }
  visit(root);
  return hashes;
}

async function prepareFixture(t, caseId = 'profile-unicode') {
  const { CASES } = await import(new URL('./calibrate-agent-ssh.mjs', import.meta.url));
  assert.ok(Array.isArray(CASES), 'CASES must be exported for benchmark consumers');
  const dir = temporary(t);
  const source = join(dir, 'source');
  mkdirSync(source);
  fixtureGit(source, ['init', '-q']);
  const files = {
    'src/config/profiles-edit.ts': Buffer.from('base profile\r\n'),
    'src/audit/query.ts': Buffer.from('base audit\n'),
    'src/ssh/sftp.ts': Buffer.from('base sftp\n'),
    'keep.bin': Buffer.from([0, 255, 128, 13, 10]),
  };
  function commit(contents) {
    const root = {};
    for (const [path, bytes] of Object.entries(contents)) {
      const parts = path.split('/');
      let node = root;
      for (const part of parts.slice(0, -1)) node = node[part] ??= {};
      node[parts.at(-1)] = fixtureGit(source, ['hash-object', '-w', '--stdin'], bytes);
    }
    function tree(node) {
      return fixtureGit(source, ['mktree'], Object.entries(node).map(([name, value]) =>
        typeof value === 'string' ? `100644 blob ${value}\t${name}\n` : `040000 tree ${tree(value)}\t${name}\n`).join(''));
    }
    return fixtureGit(source, ['commit-tree', tree(root)], 'fixture\n');
  }
  const base = commit(files);
  const fixed = Object.fromEntries(Object.entries(files).map(([path, bytes]) =>
    [path, path.endsWith('.ts') ? Buffer.concat([Buffer.from('fixed\r\n'), bytes, Buffer.from([255])]) : bytes]));
  const reference = commit(fixed);
  fixtureGit(source, ['update-ref', 'HEAD', base]);
  fixtureGit(source, ['read-tree', base]);
  for (const [path, bytes] of Object.entries(files)) {
    mkdirSync(dirname(join(source, path)), { recursive: true });
    writeFileSync(join(source, path), bytes);
  }
  assert.equal(fixtureGit(source, ['status', '--porcelain=v1']), '');
  // Only the test process substitutes synthetic history; production CLI keeps the pinned SHAs.
  const fixture = CASES.find((entry) => entry.id === caseId);
  const original = { ...fixture };
  Object.assign(fixture, { base, reference });
  t.after(() => Object.assign(fixture, original));
  return { source, output: join(dir, 'prepared'), files, fixed, fixture, commit };
}

for (const caseId of ['profile-unicode', 'audit-timestamp', 'sftp-premature-eof']) {
  test(`prepare ${caseId} exports the full base and only the selected reference bytes`, async (t) => {
    const data = await prepareFixture(t, caseId);
    const { prepare } = await import(new URL('./calibrate-agent-ssh.mjs', import.meta.url));
    assert.equal(typeof prepare, 'function');
    const before = directoryHashes(data.source);
    const result = prepare({ source: data.source, output: data.output, case: caseId });
    assert.deepEqual(readdirSync(data.output).sort(), ['manifest.json', 'reference.txt', 'repo']);
    assert.deepEqual(directoryHashes(join(data.output, 'repo')),
      Object.fromEntries(Object.entries(data.files).map(([path, bytes]) => [path, sha256(bytes)])));
    assert.deepEqual(readFileSync(join(data.output, 'reference.txt')), data.fixed[data.fixture.file]);
    const manifest = JSON.parse(readFileSync(join(data.output, 'manifest.json'), 'utf8'));
    assert.deepEqual(manifest, {
      schema_version: 1, case: caseId, source_head: data.fixture.base,
      source_base_sha: data.fixture.base, source_reference_sha: data.fixture.reference,
      source_base_tree: fixtureGit(data.source, ['rev-parse', `${data.fixture.base}^{tree}`]),
      source_file: data.fixture.file, base_file_sha256: sha256(data.files[data.fixture.file]),
      reference_file_sha256: sha256(data.fixed[data.fixture.file]), source_unchanged: true,
    });
    assert.deepEqual(result, manifest);
    assert.deepEqual(directoryHashes(data.source), before, 'including Git objects, refs, config and index bytes');
  });
}

test('prepare refuses a dirty source without changing any source bytes', async (t) => {
  const data = await prepareFixture(t);
  writeFileSync(join(data.source, 'untracked.txt'), 'do not disclose this content');
  const before = directoryHashes(data.source);
  const result = invokePrepare(data.source, data.output);
  assert.equal(result.status, 2);
  assert.equal(result.stderr.trim(), 'prepare refused: source_worktree_not_clean');
  assert.equal(result.stdout, '');
  assert.deepEqual(directoryHashes(data.source), before);
  assert.equal(existsSync(join(data.output, 'manifest.json')), false);
  if (existsSync(data.output)) assert.deepEqual(readdirSync(data.output), []);
});

test('prepare rejects missing history with a safe code and cleans its staging area', async (t) => {
  const data = await prepareFixture(t);
  const before = directoryHashes(data.source);
  // Child CLI uses the real fixed commits, which are absent from this synthetic source.
  const result = invokePrepare(data.source, data.output);
  assert.equal(result.status, 2);
  assert.equal(result.stderr.trim(), 'prepare refused: local_command_failed');
  assert.equal(result.stdout, '');
  assert.equal(existsSync(join(data.output, 'manifest.json')), false);
  assert.deepEqual(readdirSync(data.output), []);
  assert.deepEqual(directoryHashes(data.source), before);
});

test('prepare cannot bypass source containment through a directory alias', (t) => {
  const dir = temporary(t);
  const source = join(dir, 'source');
  const alias = join(dir, 'alias');
  mkdirSync(source);
  symlinkSync(source, alias, 'junction');
  const result = invokePrepare(source, join(alias, 'new'));
  assert.equal(result.status, 2);
  assert.equal(result.stderr.trim(), 'prepare refused: output_must_be_outside_source');
  assert.equal(existsSync(join(source, 'new')), false);
});

test('prepare cannot write to a source repository through a source subdirectory', async (t) => {
  const data = await prepareFixture(t);
  const before = directoryHashes(data.source);
  const result = invokePrepare(join(data.source, 'src'), join(data.source, 'new'));
  assert.equal(result.status, 2);
  assert.equal(result.stderr.trim(), 'prepare refused: output_must_be_outside_source');
  assert.deepEqual(directoryHashes(data.source), before);
});

for (const change of ['head', 'status']) {
  test(`prepare does not publish a success manifest when source ${change} changes`, async (t) => {
    const data = await prepareFixture(t);
    const { prepare } = await import(new URL('./calibrate-agent-ssh.mjs', import.meta.url));
    assert.equal(typeof prepare, 'function');
    const rename = fs.renameSync;
    t.mock.method(fs, 'renameSync', (...args) => {
      rename(...args);
      if (change === 'head') {
        const tree = fixtureGit(data.source, ['rev-parse', `${data.fixture.base}^{tree}`]);
        const next = fixtureGit(data.source, ['commit-tree', tree, '-p', data.fixture.base], 'concurrent head\n');
        fixtureGit(data.source, ['update-ref', 'HEAD', next]);
      } else writeFileSync(join(data.source, 'concurrent.txt'), 'concurrent change');
    });
    syncBuiltinESMExports();
    try {
      assert.throws(() => prepare({ source: data.source, output: data.output, case: 'profile-unicode' }),
        { message: 'source_changed_during_prepare', code: 'source_changed_during_prepare' });
    } finally {
      t.mock.restoreAll();
      syncBuiltinESMExports();
    }
    assert.equal(existsSync(join(data.output, 'manifest.json')), false);
    assert.ok(!readdirSync(data.output).some((name) => name.startsWith('.prepare-')));
  });
}

test('prepare validates the complete reference archive, not just the selected file', async (t) => {
  const data = await prepareFixture(t);
  const { prepare } = await import(new URL('./calibrate-agent-ssh.mjs', import.meta.url));
  assert.equal(typeof prepare, 'function');
  data.fixture.reference = data.commit({ ...data.fixed, '.gitattributes': Buffer.from('keep.bin export-ignore\n') });
  const before = directoryHashes(data.source);
  assert.throws(() => prepare({ source: data.source, output: data.output, case: 'profile-unicode' }),
    { code: 'snapshot_file_set_changed' });
  assert.deepEqual(readdirSync(data.output), []);
  assert.deepEqual(directoryHashes(data.source), before);
});

test('snapshot reads original objects even when the source has replacement refs', async (t) => {
  const { prepareSnapshot, isolatedEnvironment } = await import(new URL('./calibrate-agent-ssh.mjs', import.meta.url));
  const dir = temporary(t);
  const source = join(dir, 'source');
  const work = join(dir, 'work');
  mkdirSync(source); mkdirSync(work);
  fixtureGit(source, ['init', '-q']);
  const commit = (value) => {
    const blob = fixtureGit(source, ['hash-object', '-w', '--stdin'], value);
    const tree = fixtureGit(source, ['mktree'], `100644 blob ${blob}\tvalue.txt\n`);
    return fixtureGit(source, ['commit-tree', tree], 'fixture\n');
  };
  const original = commit('original\n');
  const replacement = commit('replacement\n');
  fixtureGit(source, ['update-ref', `refs/replace/${original}`, replacement]);
  const snapshot = prepareSnapshot(source, original, work, isolatedEnvironment(work));
  assert.equal(readFileSync(join(snapshot.root, 'value.txt'), 'utf8'), 'original\n');
  assert.equal(fixtureGit(source, ['rev-parse', `refs/replace/${original}`]), replacement);
});

test('missing promised objects block export instead of fetching from even a local remote', async (t) => {
  const { prepareSnapshot, isolatedEnvironment } = await import(new URL('./calibrate-agent-ssh.mjs', import.meta.url));
  const dir = temporary(t);
  const source = join(dir, 'source');
  const remote = join(dir, 'remote');
  const work = join(dir, 'work');
  for (const path of [source, remote, work]) mkdirSync(path);
  fixtureGit(source, ['init', '-q']);
  fixtureGit(remote, ['init', '--bare', '-q']);
  const blob = fixtureGit(source, ['hash-object', '-w', '--stdin'], 'promised content\n');
  const tree = fixtureGit(source, ['mktree'], `100644 blob ${blob}\tvalue.txt\n`);
  const commit = fixtureGit(source, ['commit-tree', tree], 'fixture\n');
  cpSync(join(source, '.git', 'objects'), join(remote, 'objects'), { recursive: true });
  fixtureGit(remote, ['update-ref', 'refs/heads/main', commit]);
  rmSync(join(source, '.git', 'objects', blob.slice(0, 2), blob.slice(2)));
  const env = {
    ...isolatedEnvironment(work), GIT_ALLOW_PROTOCOL: 'file', GIT_CONFIG_COUNT: '3',
    GIT_CONFIG_KEY_0: 'remote.origin.url', GIT_CONFIG_VALUE_0: remote,
    GIT_CONFIG_KEY_1: 'remote.origin.promisor', GIT_CONFIG_VALUE_1: 'true',
    GIT_CONFIG_KEY_2: 'extensions.partialClone', GIT_CONFIG_VALUE_2: 'origin',
  };
  assert.throws(() => prepareSnapshot(source, commit, work, env), /local_command_failed/);
});
