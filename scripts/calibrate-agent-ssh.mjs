import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { closeSync, cpSync, existsSync, fsyncSync, lstatSync, mkdirSync, mkdtempSync, openSync, readFileSync, readdirSync, realpathSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, isAbsolute, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { CHECKS } from './agent-ssh-oracle.mjs';

const SELF = fileURLToPath(import.meta.url);
const ORACLE = fileURLToPath(new URL('./agent-ssh-oracle.mjs', import.meta.url));
const USAGE = 'usage: node scripts/calibrate-agent-ssh.mjs --source <agent-ssh repo> --output <NEW JSON file>';
const PREPARE_USAGE = 'usage: node calibrate-agent-ssh.mjs prepare --source <repo> --case <profile-unicode|audit-timestamp|sftp-premature-eof> --output <NEW directory>';
export const CASES = [
  { id: 'profile-unicode', base: 'a481471c9ab0967db1d8ab1a0df0309ab6025b8f', reference: '4f2f8f6ca4b8ba9adefdc54b638521734fd819c3', file: 'src/config/profiles-edit.ts' },
  { id: 'audit-timestamp', base: '6bda8120b02a91d8af7798a9d27e1f5a3763e797', reference: '699711e5048a43293f070976cd7ef2d23b4a42ad', file: 'src/audit/query.ts' },
  { id: 'sftp-premature-eof', base: '6bda8120b02a91d8af7798a9d27e1f5a3763e797', reference: '699711e5048a43293f070976cd7ef2d23b4a42ad', file: 'src/ssh/sftp.ts' },
];
const hash = (bytes) => createHash('sha256').update(bytes).digest('hex');

export function classifyObservation(child, caseId) {
  if (child.error || child.status === null) {
    return { status: 'environment_blocked', reason: child.error?.code === 'ETIMEDOUT' ? 'oracle_timeout' : 'oracle_process_failed' };
  }
  let evidence;
  try { evidence = JSON.parse(child.stdout); } catch {
    return { status: 'oracle_failure', reason: 'invalid_oracle_output' };
  }
  if (!evidence || evidence.case !== caseId || !Array.isArray(evidence.checks)) {
    return { status: 'oracle_failure', reason: 'invalid_oracle_output' };
  }
  if (['environment_blocked', 'oracle_failure'].includes(evidence.status) && child.status === 2) return evidence;
  if (!Array.isArray(evidence.source_files) || evidence.source_files.length === 0
    || evidence.source_files.some((file) => typeof file.path !== 'string' || !/^[a-f0-9]{64}$/.test(file.sha256))
    || !/^[a-f0-9]{64}$/.test(evidence.dependency_files_sha256)) {
    return { status: 'oracle_failure', reason: 'missing_execution_evidence' };
  }
  const expected = CHECKS[caseId];
  if (!expected || evidence.checks.length !== expected.length || expected.some(([id, role], i) => {
    const check = evidence.checks[i];
    return check?.id !== id || check.role !== role || typeof check.passed !== 'boolean';
  })) return { status: 'oracle_failure', reason: 'incomplete_checks' };
  if (evidence.checks.some((check) => check.role === 'control' && !check.passed)) {
    return { ...evidence, status: 'oracle_failure', reason: 'positive_control_failed' };
  }
  const status = evidence.checks.every((check) => check.passed) ? 'pass' : 'defect_reproduced';
  if (evidence.status !== status || child.status !== (status === 'pass' ? 0 : 1)) {
    return { ...evidence, status: 'oracle_failure', reason: 'inconsistent_oracle_result' };
  }
  return evidence;
}

export function classifyPair(base, reference) {
  if ([base, reference].some((side) => ['environment_blocked', 'oracle_failure'].includes(side.status))) {
    return { status: 'blocked', reason: 'oracle_or_environment_blocked' };
  }
  if (base.status !== 'defect_reproduced') return { status: 'failed', reason: 'baseline_not_reproduced' };
  if (reference.status !== 'pass') return { status: 'failed', reason: 'reference_fix_failed' };
  return { status: 'calibrated', reason: null };
}

function contained(root, path) {
  const rel = relative(root, path);
  return rel !== '..' && !rel.startsWith('../') && !rel.startsWith('..\\') && !isAbsolute(rel);
}

export function isolatedEnvironment(work) {
  const env = {};
  for (const key of ['PATH', 'SystemRoot', 'WINDIR', 'PATHEXT']) {
    const found = Object.entries(process.env).find(([name]) => name.toUpperCase() === key.toUpperCase());
    if (found) env[key] = found[1];
  }
  return {
    ...env, HOME: join(work, 'home'), USERPROFILE: join(work, 'home'),
    APPDATA: join(work, 'home'), LOCALAPPDATA: join(work, 'home'),
    TMP: join(work, 'scratch'), TEMP: join(work, 'scratch'), TMPDIR: join(work, 'scratch'),
    XDG_CACHE_HOME: join(work, 'cache'), SSH_MCP_DISABLE_MAIN: '1',
    GIT_CONFIG_NOSYSTEM: '1', GIT_CONFIG_GLOBAL: join(work, 'empty-gitconfig'),
    GIT_OPTIONAL_LOCKS: '0', GIT_TERMINAL_PROMPT: '0', LC_ALL: 'C', TZ: 'UTC',
  };
}

function command(program, args, cwd, env, input) {
  const child = spawnSync(program, args, {
    cwd, env, input, timeout: 30_000, killSignal: 'SIGKILL', maxBuffer: 64 * 1024 * 1024,
    windowsHide: true,
  });
  if (child.error || child.status !== 0) throw new Error('local_command_failed');
  return child.stdout;
}

function git(source, args, env) {
  return command('git', ['--no-lazy-fetch', '--no-replace-objects', '-c', 'core.fsmonitor=false', '-C', source, ...args], undefined, env);
}

export function treeEntries(raw) {
  const entries = [];
  const names = new Set();
  for (const line of raw.toString('utf8').split('\0').filter(Boolean)) {
    const tab = line.indexOf('\t');
    const [mode, type, oid] = line.slice(0, tab).split(' ');
    const path = line.slice(tab + 1);
    if (tab < 0 || !['100644', '100755'].includes(mode) || type !== 'blob' || !/^[a-f0-9]{40}$/.test(oid)
      || path.includes('\\') || path.includes(':') || path.split('/').some((part) => ['', '.', '..', '.git'].includes(part.toLowerCase()))
      || names.has(path.toLowerCase())) throw new Error('unsafe_snapshot_entry');
    names.add(path.toLowerCase());
    entries.push({ path, oid, mode });
  }
  if (entries.length === 0) throw new Error('empty_snapshot');
  return entries;
}

function verifySnapshot(root, entries) {
  const observed = [];
  function walk(dir) {
    for (const name of readdirSync(dir)) {
      const path = join(dir, name);
      const stat = lstatSync(path);
      if (stat.isSymbolicLink()) throw new Error('snapshot_contains_link');
      if (stat.isDirectory()) walk(path);
      else if (stat.isFile()) observed.push(relative(root, path).replaceAll('\\', '/'));
      else throw new Error('snapshot_contains_special_file');
    }
  }
  walk(root);
  if (JSON.stringify(observed.sort()) !== JSON.stringify(entries.map((entry) => entry.path).sort())) {
    throw new Error('snapshot_file_set_changed');
  }
  for (const entry of entries) {
    const path = join(root, entry.path);
    const bytes = readFileSync(path);
    const oid = createHash('sha1').update(`blob ${bytes.length}\0`).update(bytes).digest('hex');
    if (oid !== entry.oid) throw new Error('snapshot_bytes_changed');
    if (process.platform !== 'win32' && Boolean(lstatSync(path).mode & 0o111) !== (entry.mode === '100755')) {
      throw new Error('snapshot_mode_changed');
    }
  }
}

export function prepareSnapshot(source, commit, work, env) {
  const root = join(work, 'snapshot');
  for (const name of ['snapshot', 'scratch', 'home', 'cache']) {
    rmSync(join(work, name), { recursive: true, force: true });
    mkdirSync(join(work, name));
  }
  const resolved = git(source, ['rev-parse', '--verify', `${commit}^{commit}`], env).toString().trim();
  if (resolved !== commit) throw new Error('commit_identity_mismatch');
  const entries = treeEntries(git(source, ['ls-tree', '-r', '-z', '--full-tree', commit], env));
  const archive = git(source, ['archive', '--format=tar', commit], env);
  command('tar', ['-xf', '-'], root, env, archive);
  verifySnapshot(root, entries);
  const tree = git(source, ['rev-parse', `${commit}^{tree}`], env).toString().trim();
  return { root, entries, tree, archive_sha256: hash(archive), files: entries.length };
}

function runSide(source, commit, caseId, work, env, oracleHash) {
  let stage = 'snapshot';
  const started = performance.now();
  try {
    const snapshot = prepareSnapshot(source, commit, work, env);
    stage = 'oracle';
    const oracle = join(work, 'oracle.mjs');
    if (hash(readFileSync(oracle)) !== oracleHash) throw new Error('oracle_integrity_changed');
    const child = spawnSync(process.execPath, [oracle, '--case', caseId,
      '--root', snapshot.root, '--dependencies', source, '--scratch', join(work, 'scratch')], {
      cwd: work, env, encoding: 'utf8', timeout: 30_000, killSignal: 'SIGKILL',
      maxBuffer: 1024 * 1024, windowsHide: true,
    });
    const evidence = classifyObservation(child, caseId);
    stage = 'integrity';
    verifySnapshot(snapshot.root, snapshot.entries);
    if (hash(readFileSync(oracle)) !== oracleHash) throw new Error('oracle_integrity_changed');
    return { commit, tree: snapshot.tree, snapshot_files: snapshot.files,
      archive_sha256: snapshot.archive_sha256, ...evidence, duration_ms: Math.round(performance.now() - started) };
  } catch (error) {
    return { commit, status: stage === 'integrity' ? 'oracle_failure' : 'environment_blocked',
      stage, reason: error.message, duration_ms: Math.round(performance.now() - started) };
  }
}

export function parseOptions(args) {
  const preparing = args[0] === 'prepare';
  if (preparing) args = args.slice(1);
  const usage = preparing ? PREPARE_USAGE : USAGE;
  if (args.length === 1 && args[0] === '--help') return null;
  const options = preparing ? { mode: 'prepare' } : {};
  const allowed = preparing ? ['--source', '--case', '--output'] : ['--source', '--output'];
  for (let i = 0; i < args.length; i += 2) {
    const key = args[i];
    if (!allowed.includes(key) || !args[i + 1] || args[i + 1].startsWith('--') || options[key.slice(2)]) {
      throw new Error(usage);
    }
    options[key.slice(2)] = key === '--case' ? args[i + 1] : resolve(args[i + 1]);
  }
  if (!options.source || !options.output || (preparing && !options.case)) throw new Error(usage);
  return options;
}

export function resolveOutputPath(path) {
  return join(realpathSync(dirname(path)), basename(path));
}

const PREPARE_ERRORS = new Set([
  'unknown_case', 'output_parent_unavailable', 'output_already_exists', 'output_must_be_outside_source',
  'source_unavailable', 'source_worktree_not_clean', 'source_changed_during_prepare', 'source_file_missing',
  'local_command_failed', 'commit_identity_mismatch', 'unsafe_snapshot_entry', 'empty_snapshot',
  'snapshot_contains_link', 'snapshot_contains_special_file', 'snapshot_file_set_changed',
  'snapshot_bytes_changed', 'snapshot_mode_changed', 'temporary_cleanup_failed',
]);

export function prepare(options) {
  try {
    const fixture = CASES.find((entry) => entry.id === options.case);
    if (!fixture) throw new Error('unknown_case');
    let output;
    try { output = resolveOutputPath(options.output); } catch { throw new Error('output_parent_unavailable'); }
    if (lstatSync(output, { throwIfNoEntry: false })) throw new Error('output_already_exists');
    let source;
    try { source = realpathSync(options.source); } catch { throw new Error('source_unavailable'); }
    if (contained(source, output)) throw new Error('output_must_be_outside_source');
    // Resolve a supplied subdirectory before making any output, so it cannot hide the repo boundary.
    try {
      source = realpathSync(git(source, ['rev-parse', '--show-toplevel'], isolatedEnvironment(output)).toString().trim());
    } catch { throw new Error('source_unavailable'); }
    if (contained(source, output)) throw new Error('output_must_be_outside_source');
    try { mkdirSync(output, { mode: 0o700 }); } catch (error) {
      if (error.code === 'EEXIST') throw new Error('output_already_exists');
      throw error;
    }
    // All writable state belongs to this newly created output. Only this staging directory is cleaned.
    const work = mkdtempSync(join(output, '.prepare-'));
    let manifest;
    try {
      for (const name of ['home', 'scratch', 'cache']) mkdirSync(join(work, name));
      writeFileSync(join(work, 'empty-gitconfig'), '', { flag: 'wx', mode: 0o600 });
      const env = isolatedEnvironment(work);
      const head = git(source, ['rev-parse', 'HEAD'], env).toString().trim();
      const before = git(source, ['status', '--porcelain=v1', '-z'], env);
      if (before.length) throw new Error('source_worktree_not_clean');
      const reference = prepareSnapshot(source, fixture.reference, work, env);
      if (!reference.entries.some((entry) => entry.path === fixture.file)) throw new Error('source_file_missing');
      const referenceBytes = readFileSync(join(reference.root, fixture.file));
      // Reusing prepareSnapshot discards the entire reference snapshot before exporting the base.
      const base = prepareSnapshot(source, fixture.base, work, env);
      if (!base.entries.some((entry) => entry.path === fixture.file)) throw new Error('source_file_missing');
      const baseBytes = readFileSync(join(base.root, fixture.file));
      renameSync(base.root, join(output, 'repo'));
      writeFileSync(join(output, 'reference.txt'), referenceBytes, { flag: 'wx', mode: 0o600 });
      const after = git(source, ['status', '--porcelain=v1', '-z'], env);
      const afterHead = git(source, ['rev-parse', 'HEAD'], env).toString().trim();
      if (!after.equals(before) || afterHead !== head) throw new Error('source_changed_during_prepare');
      manifest = {
        schema_version: 1, case: fixture.id, source_head: head,
        source_base_sha: fixture.base, source_reference_sha: fixture.reference,
        source_base_tree: base.tree, source_file: fixture.file,
        base_file_sha256: hash(baseBytes), reference_file_sha256: hash(referenceBytes), source_unchanged: true,
      };
    } finally {
      try { rmSync(work, { recursive: true, force: true }); } catch { throw new Error('temporary_cleanup_failed'); }
    }
    // A success manifest is published only after verification and staging cleanup both finish.
    writeFileSync(join(output, 'manifest.json'), JSON.stringify(manifest, null, 2) + '\n', { flag: 'wx', mode: 0o600 });
    return manifest;
  } catch (error) {
    // Never expose paths, source bytes, environment variables, or subprocess stderr in diagnostics.
    const reason = PREPARE_ERRORS.has(error.message) ? error.message
      : ['EACCES', 'EPERM', 'ENOSPC', 'EIO', 'ENOENT', 'ENOTDIR', 'EEXIST'].includes(error.code) ? error.code : 'prepare_failed';
    throw Object.assign(new Error(reason), { code: reason });
  }
}

export function calibrate(options) {
  const output = resolveOutputPath(options.output);
  const source = existsSync(options.source) ? realpathSync(options.source) : resolve(options.source);
  if (contained(source, output)) throw new Error('output_must_be_outside_source');
  const fd = openSync(output, 'wx', 0o600);
  const report = {
    schema_version: 1, purpose: 'historical_oracle_calibration', status: 'blocked',
    model_execution: 'not_run', delivery_execution: 'not_run', trials_per_case: 3,
    started_at: new Date().toISOString(), source, source_unchanged: null,
    node: process.version, platform: process.platform, arch: process.arch,
    runner_sha256: hash(readFileSync(SELF)), oracle_sha256: hash(readFileSync(ORACLE)),
    cases: CASES, results: [],
    limitations: [
      'Historical module behavior only; no Host, real SSH, UI, production logs or credentials.',
      'TypeScript is transpiled, not typechecked; this is not a full application regression suite.',
      'Installed dependencies are read-only and version-checked against each historical lockfile; npm archive integrity is not revalidated.',
      'Temporary directories and filtered environment are not an OS security sandbox.',
      'Known reference patches calibrate the oracle; they do not measure model repair ability.',
      'Evidence is finalized on normal completion or caught errors; abrupt termination can leave an empty report. Use a new output path to rerun.',
    ],
  };
  let work;
  let stage = 'source';
  try {
    work = mkdtempSync(join(tmpdir(), 'nuwa-agent-ssh-calibration-'));
    for (const name of ['home', 'scratch', 'cache']) mkdirSync(join(work, name));
    writeFileSync(join(work, 'empty-gitconfig'), '');
    const env = isolatedEnvironment(work);
    report.source_head = git(source, ['rev-parse', 'HEAD'], env).toString().trim();
    const before = git(source, ['status', '--porcelain=v1', '-z'], env);
    if (before.length) throw new Error('source_worktree_not_clean');
    cpSync(ORACLE, join(work, 'oracle.mjs'), { errorOnExist: true, force: false });
    stage = 'calibration';
    const dependencies = new Map();
    for (const fixture of CASES) {
      for (let trial = 1; trial <= 3; trial++) {
        const base = runSide(source, fixture.base, fixture.id, work, env, report.oracle_sha256);
        const reference = runSide(source, fixture.reference, fixture.id, work, env, report.oracle_sha256);
        let verdict = classifyPair(base, reference);
        for (const side of [base, reference]) {
          if (side.dependency_files_sha256) {
            const prior = dependencies.get(fixture.id);
            if (prior && prior !== side.dependency_files_sha256) verdict = { status: 'blocked', reason: 'dependency_bytes_changed' };
            dependencies.set(fixture.id, side.dependency_files_sha256);
          }
        }
        report.results.push({ case: fixture.id, trial, ...verdict, base, reference });
        process.stdout.write(`${fixture.id} trial ${trial}/3: ${verdict.status} (base=${base.status}, reference=${reference.status})\n`);
      }
    }
    stage = 'source_integrity';
    report.source_unchanged = git(source, ['status', '--porcelain=v1', '-z'], env).equals(before)
      && git(source, ['rev-parse', 'HEAD'], env).toString().trim() === report.source_head;
    if (!report.source_unchanged) throw new Error('source_changed_during_calibration');
    report.status = report.results.every((result) => result.status === 'calibrated') ? 'calibrated'
      : report.results.some((result) => result.status === 'blocked') ? 'blocked' : 'failed';
  } catch (error) {
    report.error = { stage, reason: stage === 'source' ? 'source_unavailable_or_dirty' : error.message };
    report.status = 'blocked';
  } finally {
    if (work) {
      try { rmSync(work, { recursive: true, force: true }); } catch {
        report.status = 'blocked';
        report.error = { stage: 'cleanup', reason: 'temporary_cleanup_failed' };
      }
    }
    report.finished_at = new Date().toISOString();
    report.summary = {
      pairs: report.results.length,
      calibrated: report.results.filter((result) => result.status === 'calibrated').length,
      blocked: report.results.filter((result) => result.status === 'blocked').length,
      failed: report.results.filter((result) => result.status === 'failed').length,
    };
    try {
      writeFileSync(fd, JSON.stringify(report, null, 2) + '\n');
      fsyncSync(fd);
    } finally { closeSync(fd); }
  }
  return report;
}

if (process.argv[1] && resolve(process.argv[1]) === SELF) {
  const preparing = process.argv[2] === 'prepare';
  const usage = preparing ? PREPARE_USAGE : USAGE;
  try {
    const options = parseOptions(process.argv.slice(2));
    if (!options) process.stdout.write(usage + '\n');
    else if (options.mode === 'prepare') {
      const manifest = prepare(options);
      process.stdout.write(`prepared: ${manifest.case}; source unchanged; model not run\n`);
    } else {
      const report = calibrate(options);
      process.stdout.write(`${report.status}: ${report.summary.calibrated}/${report.summary.pairs} pairs; model not run\n`);
      process.exitCode = report.status === 'calibrated' ? 0 : report.status === 'failed' ? 1 : 2;
    }
  } catch (error) {
    process.stderr.write((error.message === usage ? usage
      : `${preparing ? 'prepare' : 'calibration'} refused: ${error.code ?? 'invalid_input'}`) + '\n');
    process.exitCode = 2;
  }
}
