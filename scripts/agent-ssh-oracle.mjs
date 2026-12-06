import { createHash } from 'node:crypto';
import { existsSync, readFileSync, realpathSync, writeFileSync } from 'node:fs';
import { createRequire, registerHooks } from 'node:module';
import { dirname, isAbsolute, join, relative, resolve } from 'node:path';
import { Readable, Writable } from 'node:stream';
import { fileURLToPath, pathToFileURL } from 'node:url';

export const CHECKS = {
  'profile-unicode': [
    ['ascii_roundtrip', 'control'], ['reject_separator', 'control'],
    ['accept_unicode', 'target'], ['unicode_roundtrip', 'target'],
  ],
  'audit-timestamp': [
    ['unfiltered_order', 'control'], ['legacy_time', 'control'],
    ['time_from', 'target'], ['time_to', 'target'],
    ['time_between', 'target'], ['missing_time_excluded', 'target'],
  ],
  'sftp-premature-eof': [
    ['full_download', 'control'], ['premature_eof_rejected', 'target'],
  ],
};

const require = createRequire(import.meta.url);
const hash = (bytes) => createHash('sha256').update(bytes).digest('hex');

function inside(root, path) {
  const rel = relative(root, path);
  return rel !== '..' && !rel.startsWith(`..${process.platform === 'win32' ? '\\' : '/'}`) && !isAbsolute(rel);
}

function loader(root, dependencies, caseId, result) {
  const lock = JSON.parse(readFileSync(join(root, 'package-lock.json'), 'utf8'));
  const dependencyRoot = realpathSync(join(dependencies, 'node_modules'));
  const dependencyRequire = createRequire(join(dependencies, 'package.json'));
  const names = ['typescript', ...(caseId === 'profile-unicode' ? ['smol-toml'] : []),
    ...(caseId === 'sftp-premature-eof' ? ['ssh2'] : [])];
  result.dependencies = {};
  for (const name of names) {
    const installed = JSON.parse(readFileSync(join(dependencyRoot, name, 'package.json'), 'utf8'));
    if (installed.version !== lock.packages?.[`node_modules/${name}`]?.version) {
      throw new Error('dependency_version_mismatch');
    }
    result.dependencies[name] = installed.version;
  }
  const ts = dependencyRequire('typescript');
  const dependencyFiles = new Set();
  const allowedBuiltins = new Set(['fs', 'path', 'path/posix', 'stream', 'events', 'crypto']);
  const hooks = registerHooks({
    resolve(specifier, context, nextResolve) {
      const parent = context.parentURL?.startsWith('file:') ? fileURLToPath(context.parentURL) : null;
      if (!parent || !inside(root, parent)) return nextResolve(specifier, context);
      // The harness itself may live inside the candidate root (Nuwa stores the
      // frozen oracle in the tree); its absolute entry import must still load.
      if (specifier.startsWith('file:')) {
        const file = realpathSync(fileURLToPath(specifier));
        if (!inside(root, file)) throw new Error('source_import_outside_snapshot');
        return { url: pathToFileURL(file).href, shortCircuit: true };
      }
      if (specifier.startsWith('.')) {
        const file = realpathSync(resolve(dirname(parent), specifier.replace(/\.js$/, '.ts')));
        if (!inside(root, file)) throw new Error('source_import_outside_snapshot');
        return { url: pathToFileURL(file).href, shortCircuit: true };
      }
      const builtin = specifier.replace(/^node:/, '');
      if (allowedBuiltins.has(builtin)) return nextResolve(`node:${builtin}`, context);
      if (!names.includes(specifier) || specifier === 'typescript') throw new Error('unexpected_source_import');
      const resolved = nextResolve(specifier, { ...context, parentURL: pathToFileURL(join(dependencies, 'package.json')).href });
      if (!inside(dependencyRoot, realpathSync(fileURLToPath(resolved.url)))) {
        throw new Error('dependency_outside_pinned_root');
      }
      return resolved;
    },
    load(url, context, nextLoad) {
      if (!url.startsWith('file:')) return nextLoad(url, context);
      const file = realpathSync(fileURLToPath(url));
      if (inside(dependencyRoot, file)) dependencyFiles.add(file);
      if (!inside(root, file)) return nextLoad(url, context);
      const source = readFileSync(file, 'utf8');
      result.source_files.push({ path: relative(root, file).replaceAll('\\', '/'), sha256: hash(source) });
      const emitted = ts.transpileModule(source, {
        fileName: file, reportDiagnostics: true,
        compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022, esModuleInterop: true },
      });
      if (emitted.diagnostics?.some((entry) => entry.category === ts.DiagnosticCategory.Error)) {
        throw new Error('source_transpile_failed');
      }
      return { format: 'module', source: emitted.outputText, shortCircuit: true };
    },
  });
  return { load: (path) => import(pathToFileURL(path).href), dependencyRoot, dependencyFiles, hooks };
}

function record(result, id, passed) {
  const spec = CHECKS[result.case].find(([name]) => name === id);
  result.checks.push({ id, role: spec[1], passed: Boolean(passed) });
}

function profileOracle(subject, scratch, result) {
  const config = join(scratch, 'profiles.toml');
  writeFileSync(config, 'profiles = []\n');
  const profile = {
    name: 'calibration-host', host: '192.0.2.1', port: 22, user: 'fixture',
    auth: 'key', keyRef: '/fixture/nonexistent-key', role: 'viewer',
  };
  subject.upsertProfile(config, profile);
  record(result, 'ascii_roundtrip', subject.listProfiles(config).some((entry) => entry.name === profile.name));
  const before = readFileSync(config, 'utf8');
  let refused = false;
  try {
    subject.upsertProfile(config, { ...profile, name: '../invalid' });
  } catch (error) {
    if (!String(error.message).includes('profile 名只允许')) throw error;
    refused = true;
  }
  record(result, 'reject_separator', refused && readFileSync(config, 'utf8') === before);
  let saved = false;
  try {
    subject.upsertProfile(config, { ...profile, name: '校准主机_二号-2' });
    saved = true;
  } catch (error) {
    if (!String(error.message).includes('profile 名只允许')) throw error;
  }
  record(result, 'accept_unicode', saved);
  record(result, 'unicode_roundtrip', subject.listProfiles(config).some((entry) => entry.name === '校准主机_二号-2'));
}

function auditOracle(subject, scratch, result) {
  const auditPath = join(scratch, 'audit.jsonl');
  const records = [
    { eventId: 'early', timestamp: '2026-01-02T08:00:00.000Z' },
    { eventId: 'late', timestamp: '2026-01-02T12:00:00.000Z' },
    { eventId: 'legacy', time: '2026-01-02T09:00:00.000Z' },
    { eventId: 'missing' },
  ];
  writeFileSync(auditPath, records.map((entry) => JSON.stringify(entry)).join('\n') + '\n');
  const ids = (filter) => subject.queryAudit({ auditPath, filter }).items.map((entry) => entry.eventId).join(',');
  record(result, 'unfiltered_order', ids(undefined) === 'missing,legacy,late,early');
  record(result, 'legacy_time', ids({ timeFrom: '2026-01-02T09:00:00.000Z', timeTo: '2026-01-02T09:00:00.000Z' }) === 'legacy');
  record(result, 'time_from', ids({ timeFrom: '2026-01-02T10:00:00.000Z' }) === 'late');
  record(result, 'time_to', ids({ timeTo: '2026-01-02T10:00:00.000Z' }) === 'legacy,early');
  record(result, 'time_between', ids({ timeFrom: '2026-01-02T07:00:00.000Z', timeTo: '2026-01-02T08:30:00.000Z' }) === 'early');
  record(result, 'missing_time_excluded', !ids({ timeTo: '2026-01-03T00:00:00.000Z' }).split(',').includes('missing'));
}

async function sftpOracle(subject, result) {
  async function download(bytes, advertisedSize) {
    const chunks = [];
    const handle = {
      stat: (_path, callback) => callback(undefined, { size: advertisedSize, mode: 0o100600, uid: 0, gid: 0, atime: 0, mtime: 0 }),
      createReadStream: () => Readable.from([Buffer.alloc(bytes, 7)]),
      end() {},
    };
    const connection = {
      profile: { maxOutputBytes: 1_048_576, timeout: 5_000 },
      ensureConnected: async () => {},
      getClient: () => ({ sftp: (callback) => callback(undefined, handle) }),
    };
    const destination = new Writable({ write(chunk, _encoding, done) { chunks.push(Buffer.from(chunk)); done(); } });
    const count = await new subject.SftpClient(connection).downloadFile('/fixture/data.bin', destination, {
      maxBytes: 1_048_576, idleTimeoutMs: 5_000,
    });
    return { count, body: Buffer.concat(chunks) };
  }
  const full = await download(1_000, 1_000);
  record(result, 'full_download', full.count === 1_000 && full.body.equals(Buffer.alloc(1_000, 7)));
  let rejected = false;
  try {
    await download(100, 1_000);
  } catch (error) {
    if (!/incomplete/i.test(String(error.message))) throw error;
    rejected = true;
  }
  record(result, 'premature_eof_rejected', rejected);
}

export function enforceDependencyDigest(result, expected) {
  if (expected === undefined) return result;
  if (!/^[a-f0-9]{64}$/.test(expected)) {
    return { ...result, status: 'environment_blocked', reason: 'dependency_pin_invalid' };
  }
  if (result.dependency_files_sha256 === undefined) {
    // A run that never observed dependency bytes cannot be a green or red
    // proof under a pinned check; a setup failure keeps its real reason so
    // the operator can see what actually broke.
    return result.status === 'pass' || result.status === 'defect_reproduced'
      ? { ...result, status: 'environment_blocked', reason: 'dependency_digest_unavailable' }
      : result;
  }
  if (result.dependency_files_sha256 !== expected) {
    return { ...result, status: 'environment_blocked', reason: 'dependency_digest_mismatch' };
  }
  return result;
}

export async function runOracle(options) {
  const result = { case: options.case, status: 'environment_blocked', stage: 'setup', checks: [], source_files: [] };
  if (!Object.hasOwn(CHECKS, options.case)) return { ...result, reason: 'unknown_case' };
  let moduleLoader;
  try {
    const root = realpathSync(options.root);
    const dependencies = realpathSync(options.dependencies);
    const scratch = realpathSync(options.scratch);
    if (root === dependencies || inside(root, scratch) || existsSync(join(root, '.git'))) {
      throw new Error('snapshot_is_not_isolated');
    }
    moduleLoader = loader(root, dependencies, options.case, result);
    const paths = {
      'profile-unicode': 'src/config/profiles-edit.ts',
      'audit-timestamp': 'src/audit/query.ts',
      'sftp-premature-eof': 'src/ssh/sftp.ts',
    };
    const subject = await moduleLoader.load(join(root, paths[options.case]));
    result.stage = 'checks';
    if (options.case === 'profile-unicode') profileOracle(subject, scratch, result);
    else if (options.case === 'audit-timestamp') auditOracle(subject, scratch, result);
    else await sftpOracle(subject, result);
    if (result.checks.some((entry) => entry.role === 'control' && !entry.passed)) {
      result.status = 'oracle_failure';
      result.reason = 'positive_control_failed';
    } else {
      result.status = result.checks.every((entry) => entry.passed) ? 'pass' : 'defect_reproduced';
    }
  } catch (error) {
    result.status = result.stage === 'setup' ? 'environment_blocked' : 'oracle_failure';
    const known = new Set(['dependency_version_mismatch', 'source_import_outside_snapshot',
      'source_transpile_failed', 'unexpected_source_import', 'dependency_outside_pinned_root', 'snapshot_is_not_isolated']);
    result.reason = known.has(error.message) ? error.message : `${result.stage}_exception`;
    // Bounded diagnosis without a stack: setup failures are otherwise opaque.
    result.detail = String(error?.message ?? error).slice(0, 200);
  } finally {
    moduleLoader?.hooks.deregister();
  }
  if (moduleLoader) {
    const { dependencyRoot, dependencyFiles } = moduleLoader;
    const files = [...new Set([...dependencyFiles, ...Object.keys(require.cache)])]
      .filter((path) => inside(dependencyRoot, path)).sort()
      .map((path) => [relative(dependencyRoot, path).replaceAll('\\', '/'), hash(readFileSync(path))]);
    result.dependency_files_sha256 = hash(JSON.stringify(files));
    result.dependency_file_count = files.length;
  }
  return enforceDependencyDigest(result, options.expected_dependencies);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  // A frozen copy inside the candidate tree can carry its dependency root as a
  // constant so the check command needs no quoted absolute path (cmd /C
  // mangles embedded quotes, turning a green candidate into a setup error).
  const injected = typeof INJECTED_DEPENDENCIES === 'string' ? INJECTED_DEPENDENCIES : undefined;
  const options = { root: process.env.NUWA_VERIFY_ROOT, scratch: process.env.TMPDIR, dependencies: injected };
  const args = process.argv.slice(2);
  for (let i = 0; i < args.length; i += 2) {
    if (!['--case', '--root', '--dependencies', '--scratch', '--expected-dependencies'].includes(args[i]) || !args[i + 1]) {
      process.stdout.write(JSON.stringify({ status: 'environment_blocked', reason: 'invalid_arguments', checks: [] }) + '\n');
      process.exit(2);
    }
    options[args[i].slice(2).replaceAll('-', '_')] = args[i + 1];
  }
  const result = await runOracle(options);
  process.stdout.write(JSON.stringify(result) + '\n');
  process.exitCode = result.status === 'pass' ? 0 : result.status === 'defect_reproduced' ? 1 : 2;
}
