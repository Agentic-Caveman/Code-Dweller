import assert from 'node:assert/strict';
import { spawnSync, spawn } from 'node:child_process';
import { writeFileSync, renameSync } from 'node:fs';

if (process.argv[2] === 'cancel-grandchild') {
  process.stdout.write('cancel-grandchild-stdout-marker\n');
  process.stderr.write('cancel-grandchild-stderr-marker\n');
  setInterval(() => {}, 1000);
} else if (process.argv[2] === 'cancel-child') {
  const [markerPath, rootPid] = process.argv.slice(3);
  const grandchild = spawn(process.execPath, [process.argv[1], 'cancel-grandchild'], {
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  if (!grandchild.pid) throw new Error('grandchild PID was unavailable');
  let stdout = '', stderr = '';
  await new Promise((resolve, reject) => {
    const ready = () => {
      if (stdout.includes('cancel-grandchild-stdout-marker') && stderr.includes('cancel-grandchild-stderr-marker')) resolve();
    };
    grandchild.stdout.on('data', chunk => {
      process.stdout.write(chunk);
      stdout += chunk.toString();
      ready();
    });
    grandchild.stderr.on('data', chunk => {
      process.stderr.write(chunk);
      stderr += chunk.toString();
      ready();
    });
    grandchild.on('error', reject);
  });
  writeFileSync(`${markerPath}.tmp`, JSON.stringify({
    root: Number(rootPid), child: process.pid, grandchild: grandchild.pid,
  }));
  renameSync(`${markerPath}.tmp`, markerPath);
  process.stderr.write('cancel-child-stderr-marker\n');
  process.stdout.write('cancel-child-stdout-marker\nTREE_READY\n');
  await new Promise(() => {});
} else if (process.argv[2] === 'cancel') {
  const markerPath = process.argv[3];
  process.stdout.write('cancel-root-stdout-marker\n');
  process.stderr.write('cancel-root-stderr-marker\n');
  const child = spawn(process.execPath, [process.argv[1], 'cancel-child', markerPath, String(process.pid)], {
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  child.stdout.pipe(process.stdout);
  child.stderr.pipe(process.stderr);
  await new Promise(resolve => child.once('close', resolve));
} else if (process.argv[2] === 'marker') {
  process.stdout.write('stdout-marker');
  process.stderr.write('stderr-marker');
} else {
  const check = (stdout, stderr) => {
    assert.equal(stdout, 'stdout-marker');
    assert.equal(stderr, 'stderr-marker');
  };
  const runtimeArgs = process.versions.bun ? [] : ['--preserve-symlinks', '--preserve-symlinks-main'];
  const childArgs = [...runtimeArgs, process.argv[1], 'marker'];
  const sync = spawnSync(process.execPath, childArgs, { encoding: 'utf8' });
  assert.equal(sync.error, undefined);
  assert.equal(sync.status, 0);
  check(sync.stdout, sync.stderr);
  console.log('node-compatible-sync-capture-pass');
  const child = spawn(process.execPath, childArgs);
  let stdout = '', stderr = '';
  child.stdout.on('data', data => stdout += data);
  child.stderr.on('data', data => stderr += data);
  await new Promise((resolve, reject) => {
    child.on('error', reject);
    child.on('close', code => code === 0 ? resolve() : reject(new Error(`exit=${code}`)));
  });
  check(stdout, stderr);
  console.log('node-compatible-async-capture-pass');
  if (process.versions.bun) {
    const result = Bun.spawnSync([process.execPath, ...childArgs]);
    assert.equal(result.exitCode, 0);
    check(result.stdout.toString(), result.stderr.toString());
    console.log('bun-sync-capture-pass');
    const pending = Bun.spawn([process.execPath, ...childArgs], { stdout: 'pipe', stderr: 'pipe' });
    const [stdout, stderr, exit] = await Promise.all([
      new Response(pending.stdout).text(), new Response(pending.stderr).text(), pending.exited,
    ]);
    assert.equal(exit, 0);
    check(stdout, stderr);
    console.log('bun-async-capture-pass');
  }
  if (process.argv[2] !== 'nested') {
    const nested = spawnSync(process.execPath, [...runtimeArgs, process.argv[1], 'nested'], { encoding: 'utf8' });
    assert.equal(nested.error, undefined);
    assert.equal(nested.status, 0, nested.stderr);
    assert.ok(nested.stdout.includes('node-compatible-async-capture-pass'));
    if (process.versions.bun) assert.ok(nested.stdout.includes('bun-async-capture-pass'));
    console.log('grandchild-capture-pass');
  }
}
