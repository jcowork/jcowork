// Shared build steps. Launchers prepare native dependencies and start the result.
import { spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';

process.chdir(resolve(import.meta.dirname, '..'));
const windows = process.platform === 'win32';
const bundles = { darwin: 'app', linux: 'deb', win32: 'msi,nsis' }[process.platform];
if (!bundles) throw new Error('Unsupported build platform');

function run(command, args, cwd = '.') {
  console.log('>', command, ...args);
  return new Promise((done, reject) => {
    const child = spawn(command, args, { cwd, stdio: 'inherit' });
    child.on('error', reject);
    child.on('exit', (code, signal) => code === 0 ? done() :
      reject(new Error(command + ' failed: ' + (signal ?? code))));
  });
}
// All npm arguments below are constants. Windows installs npm as a cmd shim.
const npm = (args, cwd) => windows
  ? run('cmd.exe', ['/d', '/c', 'npm.cmd', ...args], cwd)
  : run('npm', args, cwd);

async function frontend() {
  const stamp = 'web/node_modules/.jcowork-build';
  const key = createHash('sha256').update(process.platform + process.arch + process.versions.modules)
    .update(readFileSync('web/package.json')).update(readFileSync('web/package-lock.json')).digest('hex');
  if (!existsSync(stamp) || readFileSync(stamp, 'utf8') !== key ||
      !['vite', 'typescript'].every(name => existsSync('web/node_modules/' + name + '/package.json'))) {
    await npm(['ci', '--include=dev', '--no-audit', '--no-fund'], 'web');
    writeFileSync(stamp, key);
  }
  const tests = readdirSync('web/tests').filter(f => f.endsWith('.test.mjs')).map(f => 'tests/' + f);
  await run(process.execPath, ['--test', ...tests], 'web');
  await npm(['run', 'build'], 'web');
}

async function tauri() {
  const cli = spawnSync('cargo', ['tauri', '--version'], { encoding: 'utf8' });
  if (/tauri-cli 2\./.test(cli.stdout)) return ['cargo', 'tauri'];
  // Download the prebuilt CLI alongside npm ci instead of compiling another Rust binary.
  const local = 'target/build-tools/node_modules/@tauri-apps/cli/tauri.js';
  if (!existsSync(local)) {
    await npm(['install', '--prefix', 'target/build-tools', '--no-audit', '--no-fund', '@tauri-apps/cli@2']);
  }
  return [process.execPath, resolve(local)];
}

// Fetch the host's Cargo dependencies during frontend setup. The desktop
// build itself needs web/dist in place before Tauri collects its resources.
const rust = spawnSync('rustc', ['-vV'], { encoding: 'utf8' });
const host = rust.stdout?.match(/^host: (.+)$/m)?.[1];
if (!host) throw new Error('Could not determine the Rust host target');
const [cli] = await Promise.all([
  tauri(), frontend(), run('cargo', ['fetch', '--locked', '--target', host]),
]);
await run(cli[0], [...cli.slice(1), 'build', '--bundles', bundles, '--', '--locked']);
