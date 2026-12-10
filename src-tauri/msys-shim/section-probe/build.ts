import { join, resolve } from 'node:path';
import { existsSync, mkdirSync, writeFileSync } from 'node:fs';

if (process.platform !== 'win32') throw new Error('This native diagnostic requires Windows and MSVC x64 build tools');
const repo = resolve(import.meta.dir, '../../..');
const output = join(repo, 'src-tauri/target/msys-section-poc');
const source = join(import.meta.dir, 'section_probe.cpp');
const executable = join(output, 'section_probe.exe');
const installer = join(process.env['ProgramFiles(x86)'] ?? '', 'Microsoft Visual Studio/Installer');
const vswhere = join(installer, 'vswhere.exe');
if (!existsSync(vswhere)) throw new Error(`MSVC locator not found: ${vswhere}`);
mkdirSync(output, { recursive: true });

function run(args: string[], cwd = repo) {
  const result = Bun.spawnSync(args, { cwd, stdout: 'pipe', stderr: 'pipe' });
  if (result.exitCode !== 0) throw new Error(`${args.join(' ')}\n${result.stdout}\n${result.stderr}`);
  return result.stdout.toString().trim();
}

const installation = run([
  vswhere,
  '-latest',
  '-products', '*',
  '-requires', 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64',
  '-property', 'installationPath',
]);
if (!installation || installation.includes('\n')) throw new Error('One MSVC installation is required');

const script = join(output, 'build.cmd');
writeFileSync(script, [
  '@echo off',
  `set "PATH=${installer};%PATH%"`,
  `call "${join(installation, 'VC/Auxiliary/Build/vcvars64.bat')}" >nul`,
  'if errorlevel 1 exit /b 1',
  'cd /d "%~dp0"',
  `cl /nologo /std:c++17 /EHsc /W4 /O2 /MT /DUNICODE /D_UNICODE "${source}" advapi32.lib /link /OUT:"${executable}"`,
  'exit /b %errorlevel%',
].join('\r\n'));
run(['cmd', '/c', script]);
if (!existsSync(executable)) throw new Error(`MSVC did not create ${executable}`);
console.log(`Built contained section ACL probe: ${executable}`);
