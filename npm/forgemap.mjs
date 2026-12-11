#!/usr/bin/env node
import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join } from 'node:path';

const own = JSON.parse(
  readFileSync(new URL('../package.json', import.meta.url))
);
const platform = `${process.platform}-${process.arch}`;
const name = `@kirchdev/forgemap-${platform}`;
function fail(message) {
  console.error(
    `${message}\nSee the installation instructions at https://github.com/kirchDev/forgemap/blob/HEAD/docs/1.getting-started/1.install.md`
  );
  process.exit(1);
}
if (
  ![
    'linux-x64',
    'linux-arm64',
    'darwin-x64',
    'darwin-arm64',
    'win32-x64'
  ].includes(platform)
) {
  fail(`No native forgemap package for ${platform}.`);
}
let manifest;
try {
  manifest = createRequire(import.meta.url).resolve(`${name}/package.json`);
} catch {
  // A release can go out without one platform. Installing it again changes nothing.
  if (own.optionalDependencies && !own.optionalDependencies[name]) {
    fail(
      `forgemap ${own.version} has no npm package for ${platform}. Install it with \`cargo install --locked forgemap\` or from GitHub Releases.`
    );
  }
  fail(
    `Missing ${name}. Reinstall forgemap with optional dependencies enabled.`
  );
}
const found = JSON.parse(readFileSync(manifest));
if (found.name !== name || found.version !== own.version) {
  fail(
    `Expected ${name}@${own.version}, found ${found.name}@${found.version}. Reinstall forgemap.`
  );
}
const child = spawnSync(
  join(
    dirname(manifest),
    'bin',
    process.platform === 'win32' ? 'forgemap.exe' : 'forgemap'
  ),
  process.argv.slice(2),
  {
    stdio: 'inherit',
    env: { ...process.env, FORGEMAP_NPM_BIN: process.argv[1] }
  }
);
if (child.error) fail(child.error.message);
if (child.signal) process.kill(process.pid, child.signal);
process.exit(child.status ?? 1);
