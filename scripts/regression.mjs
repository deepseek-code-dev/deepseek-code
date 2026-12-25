#!/usr/bin/env node
// Runs the tests of every crate that a change can affect.
//
//   node scripts/regression.mjs                 changes since origin/main
//   node scripts/regression.mjs --base HEAD~3   changes since another commit
//   node scripts/regression.mjs --all           every crate below
//   node scripts/regression.mjs --list          only show what would run
//   node scripts/regression.mjs --skip a,b      leave out packages that cannot be
//                                               built here; the report names them
//
// Everything is built once, then the test programs run next to each other. A
// test that fails runs once more alone, and the report names it either way.
import { spawn, spawnSync } from 'node:child_process';
import { cpus, tmpdir, totalmem } from 'node:os';
import { createWriteStream, mkdtempSync, readFileSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const args = process.argv.slice(2);
const option = (name) => args.includes(name);
const base = option('--base') ? args[args.indexOf('--base') + 1] : 'origin/main';
// Needs the Desktop libraries; checked by compiling it.
const DESKTOP = 'deepseek-code-desktop';
// Settings of the shell that runs this script and would reach the tests.
const env = Object.fromEntries(Object.entries(process.env)
  .filter(([name]) => !/^(DEEPSEEK_CODE_|GIT_)/.test(name)));
Object.assign(env, { RUST_MIN_STACK: '16777216', NO_PROXY: '127.0.0.1,localhost,::1' });

function output(command, commandArgs) {
  const result = spawnSync(command, commandArgs, { cwd: root, encoding: 'utf8', maxBuffer: 1 << 30 });
  if (result.status !== 0) {
    console.error(result.stderr);
    process.exit(2);
  }
  return result.stdout;
}

const packages = JSON.parse(output('cargo', ['metadata', '--no-deps', '--format-version', '1', '--locked'])).packages
  .map((p) => ({
    name: p.name,
    directory: relative(root, dirname(p.manifest_path)).replaceAll('\\', '/'),
    uses: p.dependencies.filter((d) => d.path).map((d) => d.name),
  }));

const changed = [
  ...output('git', ['diff', '--name-only', '--merge-base', base]).split('\n'),
  ...output('git', ['ls-files', '--others', '--exclude-standard']).split('\n'),
].filter(Boolean);
const affected = new Set(packages
  .filter((p) => option('--all') || changed.some((file) => file.startsWith(`${p.directory}/`)))
  .map((p) => p.name));
if (changed.some((file) => /^(Cargo\.(toml|lock)|\.cargo\/|vendor\/)/.test(file))) {
  packages.forEach((p) => affected.add(p.name));
}
for (let size = -1; size !== affected.size;) {
  size = affected.size;
  packages.filter((p) => p.uses.some((name) => affected.has(name))).forEach((p) => affected.add(p.name));
}

const skipped = (option('--skip') ? args[args.indexOf('--skip') + 1].split(',') : [])
  .filter((name) => affected.delete(name));
const tested = [...affected].filter((name) => name !== DESKTOP).sort();
console.log(`${changed.length} changed files. Tests: ${tested.join(', ') || 'none'}`);
if (skipped.length) console.log(`NOT TESTED: ${skipped.join(', ')}`);
if (affected.has(DESKTOP)) console.log(`Compile only: ${DESKTOP}`);
if (changed.some((file) => file.startsWith('src/'))) {
  console.log('Changed src/: also run npx tsc --noEmit and npm run test:run');
}
if (option('--list') || !affected.size) process.exit(0);

const logs = mkdtempSync(join(tmpdir(), 'dcl-regression-'));
console.log(`Logs: ${logs}`);

function cargo(commandArgs) {
  const result = spawnSync('cargo', commandArgs, {
    cwd: root, encoding: 'utf8', maxBuffer: 1 << 30, stdio: ['ignore', 'pipe', 'inherit'],
  });
  if (result.status !== 0) {
    console.log('FAILED to compile');
    process.exit(1);
  }
  return result.stdout;
}

// Compiling one of the large crates takes over 4 GB.
const jobs = Math.min(cpus().length, Math.max(1, Math.floor(totalmem() / 4.5e9)),
  Number(process.env.CARGO_BUILD_JOBS) || Infinity);
const programs = tested.length === 0 ? [] : cargo(['test', '--locked', '--no-run', '--quiet', '--jobs', String(jobs),
  '--lib', '--bins', '--tests', '--message-format', 'json-render-diagnostics',
  ...tested.flatMap((name) => ['-p', name])])
  .split('\n').filter(Boolean).map((line) => JSON.parse(line))
  .filter((message) => message.executable && message.profile?.test)
  .map((message) => ({
    name: `${message.target.name}${message.target.kind.includes('test') ? '' : '-unit'}`,
    path: message.executable,
    directory: dirname(message.manifest_path),
  }));

function run(program, extra, log) {
  return new Promise((done) => {
    const file = createWriteStream(join(logs, `${log}.log`));
    const child = spawn(program.path, extra, { cwd: program.directory, env, stdio: ['ignore', 'pipe', 'pipe'] });
    child.stdout.pipe(file, { end: false });
    child.stderr.pipe(file, { end: false });
    child.on('error', (error) => { file.end(String(error)); done(1); });
    child.on('close', (code) => file.end(() => done(code ?? 1)));
  });
}

const threads = Math.max(2, Math.floor(cpus().length / 3));
const failed = [];
const broken = [];
const queue = [...programs];
async function worker() {
  for (let program = queue.shift(); program; program = queue.shift()) {
    const started = Date.now();
    const code = await run(program, ['--test-threads', String(threads)], program.name);
    const text = readFileSync(join(logs, `${program.name}.log`), 'utf8');
    const summary = [...text.matchAll(/^test result: .*?(\d+) passed; (\d+) failed; (\d+) ignored/gm)].at(-1);
    const names = [...new Set([...text.matchAll(/^test (\S+)(?: - should panic)? \.\.\. FAILED/gm)].map((m) => m[1]))];
    names.forEach((name) => failed.push({ program, name }));
    if (code !== 0 && !names.length) broken.push(program.name);
    console.log(`${code === 0 ? 'ok    ' : 'FAILED'} ${program.name}: `
      + (summary ? `${summary[1]} passed, ${summary[2]} failed, ${summary[3]} ignored` : 'no result')
      + ` (${Math.round((Date.now() - started) / 1000)} s)`);
  }
}
await Promise.all([worker(), worker(), worker()]);

let failures = broken.length;
broken.forEach((name) => console.log(`FAILED ${name} ended without a result; see its log`));
for (const { program, name } of failed) {
  const code = await run(program, ['--exact', name], `again-${name.replaceAll(/[^\w]+/g, '-').slice(-120)}`);
  if (code !== 0) failures += 1;
  console.log(code === 0 ? `UNSTABLE ${name}: failed, then passed alone` : `FAILED ${name}: twice`);
}
if (affected.has(DESKTOP)) {
  cargo(['check', '--locked', '--quiet', '--jobs', String(jobs), '-p', DESKTOP, '--all-targets']);
  console.log(`ok     ${DESKTOP}: compiles`);
}
if (skipped.length) console.log(`NOT TESTED: ${skipped.join(', ')}`);
console.log(failures ? `${failures} failed` : 'Everything that ran passed');
process.exit(failures ? 1 : 0);
