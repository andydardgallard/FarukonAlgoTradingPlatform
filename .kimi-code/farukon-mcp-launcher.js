#!/usr/bin/env node
'use strict';

// Farukon MCP launcher.
//
// The MCP registration runs `node .kimi-code/farukon-mcp-launcher.js`; this script
// builds this repository's server when it is missing or older than its sources and
// then starts it with the inherited stdio, so a connecting client needs no typed
// command.
//
// Three rules drive everything here:
//
// 1. Never `cargo run`. The rustup shim in `~/.cargo/bin` rejects the `-p` flag with
//    `unexpected argument '-p' found` before cargo itself ever runs, so this script
//    only ever executes a real `cargo.exe` and refuses the shim by name.
// 2. Never a false "connected". stdout carries the MCP protocol and nothing else;
//    every diagnostic goes to stderr, and a build that does not produce the server
//    binary ends the process with a non-zero exit code and a message that names the
//    command to run and the file that is expected.
// 3. This launcher starts nothing that outlives it. The one build is bounded by
//    BUILD_TIMEOUT_MS below and owned as a TREE: on POSIX the build runs as the
//    leader of its own process group, on Windows it is ended with `taskkill /T`, so a
//    timeout, an interruption or the exit of this launcher also ends the `rustc` and
//    linker processes cargo started. The server it then starts owns everything IT
//    starts (farukon_mcp::process): every optimizer run and every Cargo invocation made
//    through a tool is bound to its spawn-owned job, so a timeout, an explicit stop,
//    the end of stdio or the death of the server ends that whole tree.
//
// Dependency-free on purpose: node itself is the only requirement.

const { spawn, spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

/** The repository root: this script lives in `.kimi-code/`. */
const REPO_ROOT = path.resolve(__dirname, '..');

/** The one build this launcher performs. */
const BUILD_ARGS = ['build', '--release', '-p', 'farukon_mcp'];

/** The default build bound: 30 minutes, then the whole build tree is stopped. */
const DEFAULT_BUILD_TIMEOUT_MS = 30 * 60 * 1000;

/** The smallest accepted build bound; a zero bound would stop every build at once. */
const MIN_BUILD_TIMEOUT_MS = 1000;

/** The largest accepted build bound, in milliseconds (24 hours). */
const MAX_BUILD_TIMEOUT_MS = 24 * 60 * 60 * 1000;

/** The server binary name Cargo writes for this platform. */
const EXE_SUFFIX = process.platform === 'win32' ? '.exe' : '';

/** The usage text of the closed command-line surface. */
const USAGE = [
  'usage: node .kimi-code/farukon-mcp-launcher.js [option]',
  '',
  'Without an option the launcher ensures the server binary exists (building it',
  'when it is missing or older than its sources) and then starts it on the',
  'inherited stdio, which is what the MCP registration does.',
  '',
  '  --print-cargo-path   print the cargo executable the launcher would use',
  '  --print-binary-path  print the server binary the launcher would start',
  '  --help               print this text',
].join('\n');

// ---------------------------------------------------------------------------
// Diagnostics: stderr only, because stdout carries the MCP protocol
// ---------------------------------------------------------------------------

/** Writes one line to stderr. */
function note(message) {
  process.stderr.write(`farukon_mcp launcher: ${message}\n`);
}

/** Reports a launch failure and exits with code 1. */
function fail(headline, details) {
  process.stderr.write(`farukon_mcp launcher: LAUNCH FAILED: ${headline}\n`);
  for (const line of details) {
    process.stderr.write(`  * ${line}\n`);
  }
  process.exit(1);
}

/** Reports a command-line misuse and exits with code 2. */
function misuse(message) {
  process.stderr.write(`farukon_mcp launcher: ${message}\n${USAGE}\n`);
  process.exit(2);
}

// ---------------------------------------------------------------------------
// Paths and the two documented environment inputs
// ---------------------------------------------------------------------------

/** True when `candidate` is an existing file. */
function isFile(candidate) {
  try {
    return fs.statSync(candidate).isFile();
  } catch {
    return false;
  }
}

/** The modification time of `candidate` in milliseconds, or 0 when unreadable. */
function modifiedAt(candidate) {
  try {
    return fs.statSync(candidate).mtimeMs;
  } catch {
    return 0;
  }
}

/** True when both paths name the same directory, case-insensitively on Windows. */
function samePath(left, right) {
  const normalise = (value) =>
    process.platform === 'win32'
      ? path.resolve(value).toLowerCase()
      : path.resolve(value);
  return normalise(left) === normalise(right);
}

/**
 * The cargo build directory, as cargo itself resolves it.
 *
 * `CARGO_TARGET_DIR` is the only way to override it; a relative value is resolved
 * against the directory cargo runs in (the repository root), exactly as cargo does.
 * A value that names something other than a directory is refused here rather than
 * left for cargo to fail on with a confusing message.
 */
function targetDirectory() {
  const configured = (process.env.CARGO_TARGET_DIR || '').trim();
  if (configured === '') {
    return path.join(REPO_ROOT, 'target');
  }
  const resolved = path.resolve(REPO_ROOT, configured);
  let stat;
  try {
    stat = fs.statSync(resolved);
  } catch {
    // Not created yet: cargo will create it.
    return resolved;
  }
  if (!stat.isDirectory()) {
    fail('CARGO_TARGET_DIR names a file, not a build directory.', [
      `CARGO_TARGET_DIR = ${configured}`,
      `resolved to ${resolved}`,
      'unset it or point it at a directory, then reconnect',
    ]);
  }
  return resolved;
}

/** The server binary this launcher builds and starts. */
function serverBinary() {
  return path.join(targetDirectory(), 'release', `farukon_mcp${EXE_SUFFIX}`);
}

// ---------------------------------------------------------------------------
// Cargo resolution: a real cargo.exe, never the rustup shim
// ---------------------------------------------------------------------------

/** The rustup installation directory. */
function rustupHome() {
  const configured = (process.env.RUSTUP_HOME || '').trim();
  return configured === '' ? path.join(os.homedir(), '.rustup') : configured;
}

/** The directories whose `cargo` is the rustup shim. */
function shimDirectories() {
  const cargoHome = (process.env.CARGO_HOME || '').trim();
  const home = cargoHome === '' ? path.join(os.homedir(), '.cargo') : cargoHome;
  return [path.join(home, 'bin'), path.join(os.homedir(), '.cargo', 'bin')];
}

/**
 * True when `candidate` is the rustup shim.
 *
 * The shim is the whole reason this launcher resolves cargo itself: called with
 * `-p` it answers `error: unexpected argument '-p' found` and never reaches cargo.
 * Anywhere else it is an ordinary cargo proxy, and refusing it by directory is the
 * only way to keep that failure from coming back.
 */
function isShim(candidate) {
  const directory = path.dirname(path.resolve(candidate));
  return shimDirectories().some((shim) => samePath(directory, shim));
}

/** The default toolchain name rustup records, when it can be read. */
function defaultToolchainName() {
  let text;
  try {
    text = fs.readFileSync(path.join(rustupHome(), 'settings.toml'), 'utf8');
  } catch {
    return null;
  }
  const match = /^\s*default_toolchain\s*=\s*"([^"]+)"/m.exec(text);
  return match === null ? null : match[1];
}

/**
 * Every installed toolchain cargo, the default toolchain first, then newest first.
 *
 * The default toolchain is the one the shim would have used, so preferring it keeps
 * the launcher's build identical to a plain `cargo build`; the remaining toolchains
 * follow newest first.
 */
function toolchainCargos() {
  const directory = path.join(rustupHome(), 'toolchains');
  let entries;
  try {
    entries = fs.readdirSync(directory, { withFileTypes: true });
  } catch {
    return [];
  }
  const preferred = defaultToolchainName();
  const found = [];
  for (const entry of entries) {
    if (!entry.isDirectory()) {
      continue;
    }
    const candidate = path.join(directory, entry.name, 'bin', `cargo${EXE_SUFFIX}`);
    if (isFile(candidate)) {
      found.push({ candidate, name: entry.name, modified: modifiedAt(candidate) });
    }
  }
  found.sort((left, right) => {
    const leftPreferred = left.name === preferred ? 1 : 0;
    const rightPreferred = right.name === preferred ? 1 : 0;
    if (leftPreferred !== rightPreferred) {
      return rightPreferred - leftPreferred;
    }
    if (left.modified !== right.modified) {
      return right.modified - left.modified;
    }
    return left.name.localeCompare(right.name);
  });
  return found.map((entry) => entry.candidate);
}

/** Every `cargo` on `PATH`, skipping the rustup shim directory. */
function pathCargos() {
  const separator = path.delimiter;
  const found = [];
  for (const entry of (process.env.PATH || '').split(separator)) {
    const trimmed = entry.trim().replace(/^"|"$/g, '');
    if (trimmed === '') {
      continue;
    }
    const candidate = path.join(trimmed, `cargo${EXE_SUFFIX}`);
    if (isFile(candidate) && !isShim(candidate)) {
      found.push(candidate);
    }
  }
  return found;
}

/**
 * The cargo this launcher runs, or a refusal naming every place it looked.
 *
 * Order: `CARGO` when it names an existing file, then the installed toolchains, then
 * `PATH` with the shim directory removed. The result is always a real cargo: a shim
 * path is never returned, whichever of the three named it.
 */
function resolveCargo() {
  const configured = (process.env.CARGO || '').trim();
  if (configured !== '') {
    if (!isFile(configured)) {
      note(`CARGO names ${configured}, which is not a file; ignoring it.`);
    } else if (isShim(configured)) {
      note(
        `CARGO names the rustup shim ${configured}; that is exactly what rejects "-p", so it is refused.`,
      );
    } else {
      return configured;
    }
  }
  const toolchains = toolchainCargos();
  if (toolchains.length > 0) {
    return toolchains[0];
  }
  const onPath = pathCargos();
  if (onPath.length > 0) {
    return onPath[0];
  }
  fail('no usable cargo was found, so the server binary cannot be built.', [
    `looked at CARGO, ${path.join(rustupHome(), 'toolchains', '*', 'bin', `cargo${EXE_SUFFIX}`)} and PATH (the rustup shim directory excluded)`,
    `the rustup shim in ${shimDirectories()[0]} is refused on purpose: called as a server command it dies with "unexpected argument '-p' found"`,
    'install a Rust toolchain from https://rust-lang.org/tools/install/ or set CARGO to a real cargo.exe, then reconnect',
    `the server binary is expected at: ${serverBinary()}`,
  ]);
}

// ---------------------------------------------------------------------------
// Staleness: is the binary older than the sources it was built from?
// ---------------------------------------------------------------------------

/** The workspace members declared by the root manifest. */
function workspaceMembers() {
  let manifest;
  try {
    manifest = fs.readFileSync(path.join(REPO_ROOT, 'Cargo.toml'), 'utf8');
  } catch {
    return [];
  }
  const match = /\bmembers\s*=\s*\[([^\]]*)\]/.exec(manifest);
  if (match === null) {
    return [];
  }
  const members = [];
  for (const quoted of match[1].matchAll(/"([^"]+)"|'([^']+)'/g)) {
    members.push(quoted[1] === undefined ? quoted[2] : quoted[1]);
  }
  return members;
}

/** Directory names inside a workspace member that are not build inputs. */
const SKIPPED_DIRECTORIES = new Set(['target', 'node_modules', 'vendor', 'tests']);

/** Appends every build input under `directory` to `into`. */
function collectInputs(directory, into) {
  let entries;
  try {
    entries = fs.readdirSync(directory, { withFileTypes: true });
  } catch {
    return;
  }
  for (const entry of entries) {
    const full = path.join(directory, entry.name);
    if (entry.isDirectory()) {
      if (!SKIPPED_DIRECTORIES.has(entry.name)) {
        collectInputs(full, into);
      }
    } else if (entry.isFile()) {
      into.push(full);
    }
  }
}

/** Every file whose change makes the server binary stale. */
function buildInputs() {
  const inputs = [path.join(REPO_ROOT, 'Cargo.toml'), path.join(REPO_ROOT, 'Cargo.lock')];
  for (const member of workspaceMembers()) {
    if (member.includes('*')) {
      continue;
    }
    const directory = path.join(REPO_ROOT, member);
    inputs.push(path.join(directory, 'Cargo.toml'));
    collectInputs(path.join(directory, 'src'), inputs);
    collectInputs(path.join(directory, 'static'), inputs);
    const buildScript = path.join(directory, 'build.rs');
    if (isFile(buildScript)) {
      inputs.push(buildScript);
    }
  }
  return inputs;
}

/**
 * Why the server binary must be rebuilt, or `null` when it is current.
 *
 * A missing binary is unambiguous. Otherwise the newest source the build depends on
 * decides: a source newer than the binary means cargo would produce a different
 * binary. Over-triggering is harmless (cargo answers "Finished" and does nothing);
 * under-triggering would silently serve a stale server, so the comparison walks
 * every workspace crate's sources and embedded assets, not only this crate's.
 */
function rebuildReason(binary) {
  if (!isFile(binary)) {
    return 'it does not exist yet';
  }
  const built = modifiedAt(binary);
  let newest = null;
  for (const input of buildInputs()) {
    const modified = modifiedAt(input);
    if (modified > built && (newest === null || modified > newest.modified)) {
      newest = { input, modified };
    }
  }
  return newest === null
    ? null
    : `it is older than ${path.relative(REPO_ROOT, newest.input)}`;
}

// ---------------------------------------------------------------------------
// The build
// ---------------------------------------------------------------------------

/** The build child currently running, so a timeout or a signal can end its tree. */
let activeBuild = null;

/**
 * The build bound, in milliseconds.
 *
 * `FARUKON_MCP_BUILD_TIMEOUT_MS` is the only override. It exists so the timeout path
 * — and the whole-tree termination it performs — can be exercised without waiting
 * half an hour for a real build. A value that is not a whole number inside
 * 1000..=86400000 is refused by name instead of silently becoming a zero or an
 * infinite bound.
 */
function buildTimeoutMs() {
  const configured = (process.env.FARUKON_MCP_BUILD_TIMEOUT_MS || '').trim();
  if (configured === '') {
    return DEFAULT_BUILD_TIMEOUT_MS;
  }
  if (!/^[0-9]+$/.test(configured) || Number(configured) < MIN_BUILD_TIMEOUT_MS) {
    fail(
      `FARUKON_MCP_BUILD_TIMEOUT_MS must be a whole number of milliseconds between ${MIN_BUILD_TIMEOUT_MS} and ${MAX_BUILD_TIMEOUT_MS}.`,
      [
        `FARUKON_MCP_BUILD_TIMEOUT_MS = ${JSON.stringify(configured)}`,
        'unset it to use the 30 minute default, then reconnect',
      ],
    );
  }
  const value = Number(configured);
  if (!Number.isSafeInteger(value) || value > MAX_BUILD_TIMEOUT_MS) {
    fail(
      `FARUKON_MCP_BUILD_TIMEOUT_MS must be at most ${MAX_BUILD_TIMEOUT_MS} milliseconds.`,
      [
        `FARUKON_MCP_BUILD_TIMEOUT_MS = ${JSON.stringify(configured)}`,
        'unset it to use the 30 minute default, then reconnect',
      ],
    );
  }
  return value;
}

/**
 * Ends one build child and every process it started.
 *
 * A POSIX build runs as the leader of its own process group (`detached: true`), so
 * signalling the negated group reaches cargo AND the `rustc` and linker processes it
 * spawned. On Windows `taskkill /T` walks the same tree. Ending only the direct cargo
 * would leave a compiler running after the build was reported as stopped.
 */
function terminateTree(child) {
  if (child === null || child.pid === undefined || child.exitCode !== null) {
    return;
  }
  if (process.platform === 'win32') {
    spawnSync('taskkill', ['/pid', String(child.pid), '/T', '/F'], {
      stdio: 'ignore',
      windowsHide: true,
    });
    return;
  }
  try {
    process.kill(-child.pid, 'SIGKILL');
  } catch {
    // The group is already gone, or it cannot be signalled: end the direct child.
    try {
      child.kill('SIGKILL');
    } catch {
      // Nothing is left to end.
    }
  }
}

/** Ends the build in flight when this launcher is interrupted or exits. */
function ownBuildTree() {
  for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) {
    process.on(signal, () => {
      terminateTree(activeBuild);
      process.exit(1);
    });
  }
  process.on('exit', () => {
    terminateTree(activeBuild);
  });
}

/** Runs the one fixed build, with cargo's output on stderr only. */
function runBuild(cargo) {
  return new Promise((resolve) => {
    // The bound is validated before anything is spawned, so a misconfigured bound is
    // reported instead of becoming a zero or an infinite one.
    const timeoutMs = buildTimeoutMs();
    const started = Date.now();
    let timedOut = false;
    let settled = false;
    let child = null;
    let timer = null;
    const settle = (result) => {
      if (settled) {
        return;
      }
      settled = true;
      if (timer !== null) {
        clearTimeout(timer);
      }
      activeBuild = null;
      resolve({ ...result, timedOut, durationMs: Date.now() - started });
    };
    try {
      child = spawn(cargo, BUILD_ARGS, {
        cwd: REPO_ROOT,
        // fd 2 twice: a build line can never reach stdout, which carries the protocol.
        stdio: ['ignore', 2, 2],
        windowsHide: true,
        // A group of its own, so the bound can end cargo's whole tree.
        detached: process.platform !== 'win32',
      });
    } catch (error) {
      settle({ error });
      return;
    }
    activeBuild = child;
    timer = setTimeout(() => {
      timedOut = true;
      terminateTree(child);
    }, timeoutMs);
    child.on('error', (error) => settle({ error }));
    child.on('close', (status, signal) => settle({ status, signal }));
  });
}

/** The build-failure details shared by every way a build can fail. */
function buildFailureDetails(cargo, binary, durationMs) {
  return [
    `the build command was: ${cargo} ${BUILD_ARGS.join(' ')}`,
    `the working directory was: ${REPO_ROOT}`,
    `it ran for ${Math.round(durationMs / 1000)} s and did not produce a working binary`,
    'read the cargo messages above this line: they name the file and the compiler error',
    'fix the build, then reconnect this MCP server — it builds on connect',
    `the server binary is expected at: ${binary}`,
    'you can also build it yourself and reconnect: cargo build --release -p farukon_mcp',
  ];
}

/** Builds the server when it is missing or stale, then returns its path. */
async function ensureServerBinary() {
  const binary = serverBinary();
  const reason = rebuildReason(binary);
  if (reason === null) {
    return binary;
  }
  const cargo = resolveCargo();
  note(`${binary} ${reason}; building it once with cargo ${BUILD_ARGS.join(' ')} …`);
  note('the first connect after a clean build waits for that build; later connects start at once.');
  const build = await runBuild(cargo);
  if (build.timedOut) {
    fail(
      `the build did not finish within ${Math.round(buildTimeoutMs() / 1000)} s, so it and every process it started were stopped.`,
      buildFailureDetails(cargo, binary, build.durationMs),
    );
  }
  if (build.error !== undefined) {
    fail(
      `cargo could not be started (${build.error.message}).`,
      buildFailureDetails(cargo, binary, build.durationMs),
    );
  }
  if (build.status !== 0) {
    fail(
      'the server binary could not be built, so no MCP server was started.',
      buildFailureDetails(cargo, binary, build.durationMs),
    );
  }
  if (!isFile(binary)) {
    fail(
      `the build reported success but ${binary} does not exist.`,
      buildFailureDetails(cargo, binary, build.durationMs),
    );
  }
  note(`built ${binary} in ${Math.round(build.durationMs / 1000)} s; starting it.`);
  return binary;
}

// ---------------------------------------------------------------------------
// The server
// ---------------------------------------------------------------------------

/** Starts the server on the inherited stdio and exits with its exit code. */
function startServer(binary) {
  const result = spawnSync(binary, [], {
    cwd: REPO_ROOT,
    stdio: 'inherit',
  });
  if (result.error !== undefined) {
    fail(`the server binary ${binary} could not be started (${result.error.message}).`, [
      'the MCP client sees a closed connection, never a working server',
      'rebuild it with: cargo build --release -p farukon_mcp',
    ]);
  }
  if (result.status === null) {
    // Killed by a signal: report the interruption honestly.
    process.exit(1);
  }
  process.exit(result.status);
}

/** The closed command-line surface. */
function parseArguments(argv) {
  if (argv.length === 0) {
    return 'run';
  }
  if (argv.length > 1) {
    misuse(`at most one option is accepted, got ${argv.length}`);
  }
  switch (argv[0]) {
    case '--print-cargo-path':
      return 'print-cargo';
    case '--print-binary-path':
      return 'print-binary';
    case '--help':
      return 'help';
    default:
      misuse(`unknown argument ${JSON.stringify(argv[0])}`);
      return 'help';
  }
}

/** The entry point. */
async function main() {
  const command = parseArguments(process.argv.slice(2));
  switch (command) {
    case 'print-cargo':
      process.stdout.write(`${resolveCargo()}\n`);
      return;
    case 'print-binary':
      process.stdout.write(`${serverBinary()}\n`);
      return;
    case 'help':
      process.stdout.write(`${USAGE}\n`);
      return;
    default:
      startServer(await ensureServerBinary());
  }
}

// The build is owned from the first moment: an interruption or an exit ends it.
ownBuildTree();
main().catch((error) => {
  const message = error instanceof Error ? error.message : String(error);
  fail(`the launcher failed unexpectedly (${message}).`, [
    'the MCP client sees a closed connection, never a working server',
    `run it by hand to see the failure: node ${path.join('.kimi-code', 'farukon-mcp-launcher.js')}`,
  ]);
});
