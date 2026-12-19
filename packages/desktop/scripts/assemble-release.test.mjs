import assert from 'node:assert/strict';
import { createHash, generateKeyPairSync, verify } from 'node:crypto';
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';
import { parse } from 'yaml';

const script = fileURLToPath(new URL('./assemble-release.mjs', import.meta.url));
const version = '2.3.4';
const layouts = [
  ['mac-arm64', 'latest-mac.yml', ['mac-arm64.zip', 'mac-arm64.dmg']],
  ['mac-x64', 'latest-mac.yml', ['mac-x64.zip', 'mac-x64.dmg']],
  ['windows-x64', 'latest.yml', ['win-x64.exe']],
  ['linux-x64', 'latest-linux.yml', ['linux-x86_64.AppImage', 'linux-amd64.deb']],
];

function fixture(t, releaseVersion = version) {
  const version = releaseVersion;
  const root = mkdtempSync(path.join(tmpdir(), 'crab-desktop-release-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const input = path.join(root, 'input');
  const output = path.join(root, 'output');
  for (const [dir, channel, names] of layouts) {
    const folder = path.join(input, dir);
    mkdirSync(folder, { recursive: true });
    const files = names.map((suffix) => {
      const url = `Crab-${version}-${suffix}`;
      const data = Buffer.from(`installer: ${url}`);
      writeFileSync(path.join(folder, url), data);
      return { url, sha512: createHash('sha512').update(data).digest('base64'), size: data.length };
    });
    const prefix = version.includes('-') ? version.split('-')[1].split('.')[0] : 'latest';
    writeFileSync(path.join(folder, channel.replace('latest', prefix)), JSON.stringify({ version, files, path: files[0].url, sha512: files[0].sha512, releaseDate: '2026-01-01T00:00:00.000Z' }));
  }
  const runtimes = path.join(input, 'remote-runtimes'); mkdirSync(runtimes);
  for (const platform of ['darwin', 'linux']) for (const arch of ['arm64', 'x64']) {
    const prefix = `Crab-${version}-runtime-${platform}-${arch}`; const hashes = {};
    for (const name of ['crab', 'crab-desktop-agent']) {
      const data = Buffer.from(`${prefix}/${name}`); writeFileSync(path.join(runtimes, `${prefix}-${name}`), data); hashes[name] = createHash('sha256').update(data).digest('hex');
    }
    writeFileSync(path.join(runtimes, `${prefix}.json`), JSON.stringify({ version, platform, arch, hashes }));
  }
  const blockmap = `Crab-${version}-mac-arm64.zip.blockmap`;
  writeFileSync(path.join(input, 'mac-arm64', blockmap), 'blockmap');
  const assemble = () => spawnSync(process.execPath, [script, version, input, output], { encoding: 'utf8' });
  return { input, output, assemble, blockmap };
}

test('signs the exact published checksums and rejects mismatched signing keys', t => {
  const { input, output } = fixture(t);
  const { publicKey, privateKey } = generateKeyPairSync('ed25519');
  const assemble = key => spawnSync(process.execPath, [script, version, input, output, '--sign'], {
    encoding: 'utf8',
    env: {
      ...process.env,
      DESKTOP_UPDATE_PUBLIC_KEY: key.export({ type: 'spki', format: 'pem' }),
      DESKTOP_UPDATE_PRIVATE_KEY: privateKey.export({ type: 'pkcs8', format: 'pem' }),
    },
  });
  const mismatch = assemble(generateKeyPairSync('ed25519').publicKey);
  assert.notEqual(mismatch.status, 0);
  assert.match(mismatch.stderr, /signing keys do not match/);
  const result = assemble(publicKey);
  assert.equal(result.status, 0, result.stderr);
  const file = path.join(output, 'SHA256SUMS-desktop.txt');
  assert.ok(verify(null, readFileSync(file), publicKey, readFileSync(file + '.sig')));
});

test('publishes alpha metadata without a stable update channel', (t) => {
  const version = '2.0.0-alpha.1';
  const { output, assemble } = fixture(t, version);
  const result = assemble();
  assert.equal(result.status, 0, result.stderr);
  for (const name of ['alpha-mac.yml', 'alpha.yml', 'alpha-linux.yml']) {
    assert.equal(parse(readFileSync(path.join(output, name), 'utf8')).version, version);
  }
  assert.throws(() => readFileSync(path.join(output, 'latest-mac.yml')), { code: 'ENOENT' });
});

test('assembles update channels, installers and verifiable checksums for all platforms', async (t) => {
  const { input, output, assemble, blockmap } = fixture(t);
  const result = assemble();
  assert.equal(result.status, 0, result.stderr);
  const mac = parse(readFileSync(path.join(output, 'latest-mac.yml'), 'utf8'));
  assert.equal(readFileSync(path.join(output, blockmap), 'utf8'), readFileSync(path.join(input, 'mac-arm64', blockmap), 'utf8'));
  for (const line of readFileSync(path.join(output, 'SHA256SUMS-desktop.txt'), 'utf8').trim().split('\n')) {
    const [hash, name] = line.split('  ');
    assert.equal(createHash('sha256').update(readFileSync(path.join(output, name))).digest('hex'), hash, name);
  }
  assert.equal(parse(readFileSync(path.join(output, 'latest.yml'), 'utf8')).version, version);
  assert.deepEqual(mac.files.map(file => file.url), layouts.slice(0, 2).flatMap(([, , files]) => files.map(name => `Crab-${version}-${name}`)));
  const linux = parse(readFileSync(path.join(output, 'latest-linux.yml'), 'utf8'));
  assert.deepEqual(linux.files.map(file => file.url), layouts[3][2].map(name => `Crab-${version}-${name}`));
});

for (const [name, mutate, message] of [
  ['missing remote runtime', ({ input }) => rmSync(path.join(input, 'remote-runtimes', `Crab-${version}-runtime-linux-arm64-crab`)), /ENOENT/],
  ['corrupted remote runtime', ({ input }) => writeFileSync(path.join(input, 'remote-runtimes', `Crab-${version}-runtime-darwin-x64-crab`), 'corrupted'), /Remote runtime checksum mismatch/],
  ['corrupted installer', ({ input }) => writeFileSync(path.join(input, 'windows-x64', `Crab-${version}-win-x64.exe`), 'corrupt'), /does not match/],
  ['missing installer', ({ input }) => rmSync(path.join(input, 'linux-x64', `Crab-${version}-linux-amd64.deb`)), /ENOENT/],
  ['missing DEB update metadata', ({ input }) => {
    const file = path.join(input, 'linux-x64', 'latest-linux.yml');
    const data = JSON.parse(readFileSync(file)); data.files = data.files.slice(0, 1); writeFileSync(file, JSON.stringify(data));
  }, /Missing DEB update installer/],
  ['wrong version', ({ input }) => {
    const file = path.join(input, 'linux-x64', 'latest-linux.yml');
    const data = JSON.parse(readFileSync(file)); data.version = '2.3.5'; writeFileSync(file, JSON.stringify(data));
  }, /metadata or version/],
  ['conflicting macOS release policy', ({ input }) => {
    const file = path.join(input, 'mac-x64', 'latest-mac.yml');
    const data = JSON.parse(readFileSync(file)); data.stagingPercentage = 10; writeFileSync(file, JSON.stringify(data));
  }, /conflicting release policy/],
]) {
  test(`refuses ${name} before writing a release`, (t) => {
    const setup = fixture(t);
    mutate(setup);
    const result = setup.assemble();
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, message);
    assert.throws(() => readFileSync(path.join(setup.output, 'latest-mac.yml')), { code: 'ENOENT' });
  });
}
