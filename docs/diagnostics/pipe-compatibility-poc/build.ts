// Run with Bun from the repository root. Outputs stay in Cargo's ignored target directory.
import { join, resolve } from 'node:path';
import { mkdirSync, writeFileSync } from 'node:fs';

if (process.platform !== 'win32') throw new Error('This diagnostic requires Windows and MSVC x64 build tools');
const repo = resolve(import.meta.dir, '../../..');
const output = join(repo, 'src-tauri/target/pipe-compatibility-poc');
const detours = join(output, 'detours');
const revision = 'e4bfd6b03e50de46b47abfbd1e46b384f0c5f833';
mkdirSync(output, { recursive: true });
function run(args: string[], cwd = repo) {
  const result = Bun.spawnSync(args, { cwd, stdout: 'pipe', stderr: 'pipe' });
  if (result.exitCode !== 0) throw new Error(`${args.join(' ')}\n${result.stdout}\n${result.stderr}`);
  return result.stdout.toString().trim();
}
if (!(await Bun.file(join(detours, '.git/HEAD')).exists())) {
  run(['rtk', 'git', 'clone', '--depth', '1', '--branch', 'v4.0.1', 'https://github.com/microsoft/Detours.git', detours]);
}
if (run(['rtk', 'proxy', 'git', '-C', detours, 'rev-parse', 'HEAD']) !== revision) {
  throw new Error('Unexpected Detours revision; refusing to build the diagnostic');
}
const installer = join(process.env['ProgramFiles(x86)']!, 'Microsoft Visual Studio/Installer');
const installation = run([join(installer, 'vswhere.exe'), '-latest', '-products', '*', '-requires', 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64', '-property', 'installationPath']);
if (!installation || installation.includes('\n')) throw new Error('One MSVC installation is required');
const script = join(output, 'build.cmd');
const source = join(import.meta.dir, 'pipe_compat.cpp');
writeFileSync(script, [
  '@echo off',
  `set "PATH=${installer};%PATH%"`,
  `call "${join(installation, 'VC/Auxiliary/Build/vcvars64.bat')}" >nul`,
  'if errorlevel 1 exit /b 1',
  'cd /d "%~dp0detours\\src"',
  'rtk proxy nmake /nologo',
  'if errorlevel 1 exit /b 1',
  'cd /d "%~dp0"',
  `rtk proxy cl /nologo /std:c++17 /EHsc /O2 /MT /DPIPE_COMPAT_DLL /LD /Idetours\\include "${source}" detours\\lib.X64\\detours.lib advapi32.lib /link /Brepro /OUT:pipe-compat.dll`,
  'if errorlevel 1 exit /b 1',
  `rtk proxy cl /nologo /std:c++17 /EHsc /O2 /MT /DPIPE_COMPAT_DLL /DCDW_MSYS_SHIM_PRODUCTION /LD /Idetours\\include "${source}" detours\\lib.X64\\detours.lib advapi32.lib /link /Brepro /OUT:cdw-msys-shim.dll`,
  'if errorlevel 1 exit /b 1',
  `rtk proxy cl /nologo /std:c++17 /EHsc /O2 /MT /Idetours\\include "${source}" detours\\lib.X64\\detours.lib advapi32.lib /link /Brepro /OUT:pipe-compat-probe.exe`,
  'exit /b %errorlevel%',
].join('\r\n'));
run(['rtk', 'proxy', 'cmd', '/c', script]);
console.log(`Built controlled x64 pipe experiment in ${output}`);
