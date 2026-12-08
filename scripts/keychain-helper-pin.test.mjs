import assert from 'node:assert/strict';
import { chmodSync, cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { BUNDLE_PATH, HELPER, checkPin, fatArchitectures } from './keychain-helper-pin.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');

function copy(t) {
  const directory = mkdtempSync(join(tmpdir(), 'bento-helper-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  for (const file of ['keychain-helper/pin.json', HELPER, 'src-tauri/tauri.conf.json']) {
    mkdirSync(dirname(join(directory, file)), { recursive: true });
    cpSync(join(root, file), join(directory, file));
  }
  return directory;
}

test('the committed helper matches its pin and is shipped by the bundle config', () => {
  const pin = checkPin(root);
  assert.equal(pin.identifier, 'com.apphub.keychain-helper');
  assert.deepEqual(Object.keys(pin.cdhash).sort(), ['arm64', 'x86_64']);
});

test('a changed helper fails the check', t => {
  const directory = copy(t);
  const path = join(directory, HELPER);
  const bytes = readFileSync(path);
  bytes[bytes.length - 1] ^= 0xff;
  writeFileSync(path, bytes);
  chmodSync(path, 0o755);
  assert.throws(() => checkPin(directory), /changed: sha256/);
});

test('a non-executable helper fails the check', t => {
  const directory = copy(t);
  chmodSync(join(directory, HELPER), 0o644);
  assert.throws(() => checkPin(directory), /not executable/);
});

test('the bundle config must copy the helper as is', t => {
  const directory = copy(t);
  const configPath = join(directory, 'src-tauri/tauri.conf.json');
  const config = JSON.parse(readFileSync(configPath, 'utf8'));
  delete config.bundle.macOS.files[BUNDLE_PATH];
  writeFileSync(configPath, JSON.stringify(config));
  assert.throws(() => checkPin(directory), /must copy/);
});

test('a malformed pin fails the check', t => {
  const directory = copy(t);
  const pinPath = join(directory, 'keychain-helper/pin.json');
  const pin = JSON.parse(readFileSync(pinPath, 'utf8'));
  pin.cdhash.x86_64 = 'nope';
  writeFileSync(pinPath, JSON.stringify(pin));
  assert.throws(() => checkPin(directory), /cdhash.x86_64/);
});

test('universal binaries list their architectures', () => {
  const fat = Buffer.alloc(48);
  fat.writeUInt32BE(0xcafebabe, 0);
  fat.writeUInt32BE(2, 4);
  fat.writeUInt32BE(0x0100000c, 8);
  fat.writeUInt32BE(0x01000007, 28);
  assert.deepEqual(fatArchitectures(fat), ['arm64', 'x86_64']);
  assert.deepEqual(fatArchitectures(Buffer.from([0xcf, 0xfa, 0xed, 0xfe, 0, 0, 0, 0])), []);
});
