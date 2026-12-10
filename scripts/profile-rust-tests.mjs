import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { createWriteStream, existsSync, mkdirSync, mkdtempSync, realpathSync, writeFileSync } from 'node:fs';
import { availableParallelism } from 'node:os';
import { dirname, isAbsolute, join, relative, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';

// Diagnostic only. The standard Cargo/PR/release gates remain authoritative.
// Ignored tests can provision accounts, mutate oracle data, or require live
// hardware: inventory them, but never run them by blanket --include-ignored.
const root = realpathSync(resolve(dirname(fileURLToPath(import.meta.url)), '..'));
const tauri = join(root, 'src-tauri');
const argv = process.argv.slice(2);
const options = { runs: 3, features: '', threads: null, filters: [] };
while (argv.length) {
  const key = argv.shift();
  if (key === '--help') {
    console.log('node scripts/profile-rust-tests.mjs [--runs N] [--features LIST] [--threads N] [--filter SUBSTRING]');
    console.log('Profiles all non-ignored tests across Cargo --all-targets; reports ignored tests separately. Repeat --filter for a focused diagnostic.');
    process.exit(0);
  }
  const value = argv.shift();
  assert(value && !value.startsWith('--'), `missing value for ${key}`);
  if (key === '--runs') options.runs = Number(value);
  else if (key === '--features') options.features = value;
  else if (key === '--threads') options.threads = Number(value);
  else if (key === '--filter') options.filters.push(value);
  else throw new Error(`unknown option ${key}`);
}
assert(Number.isSafeInteger(options.runs) && options.runs > 0, 'runs must be a positive integer');
assert(options.threads === null || Number.isSafeInteger(options.threads) && options.threads > 0, 'threads must be positive');
const artifactRoot = process.env.CODE_DWELLER_DEV_ARTIFACT_ROOT || join(dirname(root), 'code-dweller-dev-artifacts', root.split(/[\\/]/).at(-1));
assert(isAbsolute(artifactRoot), 'artifact root must be absolute');
function outside(candidate) {
  const rel = relative(root, candidate);
  return rel === '..' || rel.startsWith(`..${process.platform === 'win32' ? '\\' : '/'}`) || isAbsolute(rel);
}
assert(outside(resolve(artifactRoot)), 'profiling evidence must be outside the checkout');
mkdirSync(artifactRoot, { recursive: true });
assert(outside(realpathSync(artifactRoot)), 'artifact root resolves inside the checkout');
const output = mkdtempSync(join(realpathSync(artifactRoot), 'rust-profile-'));
console.log('Rust profiling evidence:', output);
const env = { ...process.env };
// Only libtest's diagnostic formatter needs this; never bootstrap compilation.
delete env.RUSTC_BOOTSTRAP;
const harnessEnv = { ...env, RUSTC_BOOTSTRAP: '1' };
const buildArgs = ['test', '--locked', '--all-targets', '--no-run', '--message-format=json'];
if (options.features) buildArgs.push('--features', options.features);
const build = spawnSync('cargo', buildArgs, { cwd: tauri, env, encoding: 'utf8', maxBuffer: 128 * 1024 * 1024, windowsHide: true });
writeFileSync(join(output, 'cargo-build.ndjson'), build.stdout || '');
writeFileSync(join(output, 'cargo-build.stderr.log'), build.stderr || '');
process.stderr.write(build.stderr || '');
if (build.error) throw build.error;
assert.equal(build.status, 0, 'Cargo test build failed');
const targets = (build.stdout || '').split(/\r?\n/).filter(Boolean).map(line => JSON.parse(line))
  .filter(x => x.reason === 'compiler-artifact' && x.profile?.test && x.executable)
  .map(x => ({ id: `${x.package_id}|${x.target.kind.join(',')}|${x.target.name}`, executable: x.executable }));
assert(targets.length > 0 && new Set(targets.map(t => t.id)).size === targets.length, 'missing or duplicate Cargo test harnesses');
function inventory(target, ignored = false) {
  const args = [...options.filters, '--list', '--format', 'terse', ...(ignored ? ['--ignored'] : [])];
  const result = spawnSync(target.executable, args, { cwd: tauri, env: harnessEnv, encoding: 'utf8', maxBuffer: 16 * 1024 * 1024, windowsHide: true });
  if (result.error) throw result.error;
  assert.equal(result.status, 0, `${target.id}: inventory failed`);
  return result.stdout.split(/\r?\n/).filter(s => s.endsWith(': test')).map(s => s.slice(0, -6));
}
const tests = new Map();
for (const target of targets) {
  assert(existsSync(target.executable), `missing ${target.executable}`);
  const ignored = new Set(inventory(target, true));
  target.names = inventory(target);
  assert(new Set(target.names).size === target.names.length, `duplicate names: ${target.id}`);
  for (const name of target.names) tests.set(`${target.id}|${name}`, { target: target.id, name, ignored: ignored.has(name), observations: [] });
}
assert(tests.size > 0, 'zero tests matched');
writeFileSync(join(output, 'inventory.json'), JSON.stringify({ options, availableParallelism: availableParallelism(), targets, tests: [...tests.values()] }, null, 2));
let failed = false;
const runs = [];
function streamHarness(target, run) {
  return new Promise((done, reject) => {
    const args = [...options.filters, '-Z', 'unstable-options', '--format', 'json', '--report-time'];
    if (options.threads !== null) args.push(`--test-threads=${options.threads}`);
    const stem = `run-${run}-target-${targets.indexOf(target)}`;
    const raw = createWriteStream(join(output, `${stem}.ndjson`));
    const stderr = createWriteStream(join(output, `${stem}.stderr.log`));
    const child = spawn(target.executable, args, { cwd: tauri, env: harnessEnv, windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'] });
    child.stderr.pipe(stderr);
    const seen = new Set();
    let suite, startedCount, nonJsonLines = 0, malformed = false;
    const totals = { ok: 0, failed: 0, ignored: 0 };
    const start = performance.now();
    let lastProgress = start;
    const lines = createInterface({ input: child.stdout, crlfDelay: Infinity });
    lines.on('line', line => {
      raw.write(`${line}\n`);
      let e;
      try { e = JSON.parse(line); } catch {
        // Child processes can write directly to the harness stdout (e.g. mklink).
        // Retain their output, but reconcile every test and suite count below.
        nonJsonLines++;
        if (/^\s*\{\s*"type"\s*:/.test(line)) malformed = true;
        return;
      }
      if (!e || typeof e !== 'object') return;
      if (e.type === 'suite' && e.event === 'started') {
        if (startedCount !== undefined) malformed = true;
        startedCount = e.test_count;
      }
      if (e.type === 'suite' && ['ok', 'failed'].includes(e.event)) {
        if (suite) malformed = true;
        suite = e;
      }
      if (e.type !== 'test' || !['ok', 'failed', 'ignored'].includes(e.event)) return;
      const row = tests.get(`${target.id}|${e.name}`);
      if (!row || seen.has(e.name)) { malformed = true; return; }
      seen.add(e.name);
      totals[e.event]++;
      const timed = typeof e.exec_time === 'number' && Number.isFinite(e.exec_time) && e.exec_time >= 0;
      if (row.ignored !== (e.event === 'ignored') || e.event !== 'ignored' && !timed) malformed = true;
      row.observations.push({ run, status: e.event, seconds: timed ? e.exec_time : null });
      if (e.event === 'failed') console.log(`FAIL run ${run}: ${e.name}`);
      if (performance.now() - lastProgress > 10000) {
        console.log(`run ${run}: ${seen.size}/${target.names.length} ${target.id.split('|').at(-1)}`);
        lastProgress = performance.now();
      }
    });
    child.once('error', error => { raw.end(); stderr.end(); reject(error); });
    child.once('close', (code, signal) => {
      raw.end(); stderr.end();
      const complete = !malformed && !!suite && startedCount === target.names.length
        && seen.size === target.names.length && suite.passed === totals.ok
        && suite.failed === totals.failed && suite.ignored === totals.ignored;
      for (const name of target.names) if (!seen.has(name)) tests.get(`${target.id}|${name}`).observations.push({ run, status: 'not-observed', seconds: null });
      done({ run, target: target.id, exitCode: code, signal, complete, nonJsonLines, wallSeconds: (performance.now() - start) / 1000, suite });
    });
  });
}
function save() {
  const rows = [...tests.values()].map(t => {
    const executed = t.observations.filter(x => ['ok', 'failed'].includes(x.status));
    const seconds = executed.map(x => x.seconds).filter(x => x !== null).sort((a, b) => a - b);
    const failures = executed.filter(x => x.status === 'failed').length;
    const n = seconds.length;
    const median = n ? (seconds[Math.floor((n - 1) / 2)] + seconds[Math.floor(n / 2)]) / 2 : null;
    return { ...t, executed: executed.length, failures, failureRate: executed.length ? failures / executed.length : null, medianSeconds: median, maxSeconds: n ? seconds[n - 1] : null };
  }).sort((a, b) => (b.medianSeconds ?? -1) - (a.medianSeconds ?? -1));
  writeFileSync(join(output, 'profile.json'), JSON.stringify({ options, runs, tests: rows }, null, 2));
  const csv = x => `"${String(x ?? '').replaceAll('"', '""')}"`;
  writeFileSync(join(output, 'profile.csv'), ['target,name,ignored,executed,failures,failure_rate,median_seconds,max_seconds', ...rows.map(x => [x.target,x.name,x.ignored,x.executed,x.failures,x.failureRate,x.medianSeconds,x.maxSeconds].map(csv).join(','))].join('\n') + '\n');
}
for (let run = 1; run <= options.runs; run++) {
  for (const target of targets) {
    const r = await streamHarness(target, run);
    runs.push(r);
    failed ||= !r.complete || r.exitCode !== 0 || r.suite?.failed > 0;
    console.log(JSON.stringify(r));
    save(); // Retain evidence even if a later target fails or is interrupted.
  }
}
process.exitCode = failed ? 1 : 0;
