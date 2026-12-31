#!/usr/bin/env bash
# Runs inside the exported CI image with a fresh workspace and no network.
set -euo pipefail
[[ $(id -u):$(id -g) == 65534:65534 && $PWD == /tmp/job && $(uname -m) == x86_64 ]]
export HOME=/tmp/job/home TMPDIR=/tmp/job CI=true RUNNER_ENVIRONMENT=self-hosted
mkdir "$HOME" workspace temp
cd workspace
tar -xf -
git init -q
git add -f .
git --version
python3 --version
openssl version
shellcheck --version
prlimit --nproc
pkg-config --modversion fuse3 openssl
protoc --version
cmake --version
cc --version
c++ --version
ld.lld --version
# Exercise the same action entrypoint and file commands as the step collector.
export RUNNER_OS=Linux RUNNER_ARCH=X64 RUNNER_TEMP=/tmp/job/temp RUNNER_TOOL_CACHE=/probe/cache/tool_cache
export GITHUB_ACTIONS=true GITHUB_WORKSPACE=$PWD GITHUB_OUTPUT=/tmp/job/output
export GITHUB_PATH=/tmp/job/path GITHUB_STATE=/tmp/job/state
touch "$GITHUB_OUTPUT" "$GITHUB_PATH" "$GITHUB_STATE"
[[ $(/probe/runtime/bin/node -v) == v20.* ]]
env INPUT_NODE-VERSION=22 INPUT_CACHE=npm INPUT_CACHE-DEPENDENCY-PATH=packages/ui/package-lock.json \
    /probe/runtime/bin/node /probe/setup-node/dist/setup/index.js
[[ $(node -v) == v22.* && $(cat "$GITHUB_PATH")/node == "$(command -v node)" ]]
grep -Fx "$(node -v)" "$GITHUB_OUTPUT"
workflow=.github/workflows/rust.yml
rust=$(sed -n "s/^  RUSTUP_TOOLCHAIN: '\([^']*\)'$/\1/p" "$workflow")
lint=$(sed -n 's/^          version=\([0-9.]*\)$/\1/p' "$workflow")
[[ -n $rust && -n $lint ]]
RUSTUP_TOOLCHAIN="$rust" RUSTUP_AUTO_INSTALL=0 bash crab/scripts/ci-rust.sh
version=$(actionlint -version | head -n1)
[[ ${version#v} == "$lint" ]]
actionlint
cargo fetch --offline --locked
/usr/bin/time -v cargo check-layout
npm ci --offline --prefix crates/crab-server/tests/actions/language --ignore-scripts
npm ci --offline --prefix packages/web
cd packages/ui
npm ci --offline
node --input-type=module <<'JS'
import { chromium } from '@playwright/test';
import { createServer } from 'node:http';
const server = createServer((_, res) => res.end('Crab CI'));
server.listen(0, '127.0.0.1');
const browser = await chromium.launch();
try {
  const page = await browser.newPage();
  const response = await page.goto(`http://127.0.0.1:${server.address().port}`);
  if (await response.text() !== 'Crab CI') throw Error('loopback check failed');
  console.log('Chromium', browser.version(), 'loopback OK');
} finally {
  await browser.close();
  server.close();
}
JS
