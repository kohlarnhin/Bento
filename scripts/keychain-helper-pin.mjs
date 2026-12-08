// Checks the committed keychain helper (keychain-helper/bin) against keychain-helper/pin.json and
// that the app bundle ships it unchanged. The helper is built and signed once; releases must
// never rebuild or alter it, or its cdhash changes and the keychain asks again after updating.
import { createHash } from 'node:crypto';
import { readFileSync, realpathSync, statSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

export const HELPER = 'keychain-helper/bin/bento-keychain-helper';
export const BUNDLE_PATH = 'MacOS/bento-keychain-helper';
const CPU_X86_64 = 0x01000007;
const CPU_ARM64 = 0x0100000c;

/** Architectures of a universal (fat) Mach-O file, or an empty list for anything else. */
export function fatArchitectures(bytes) {
  if (bytes.length < 8 || bytes.readUInt32BE(0) !== 0xcafebabe) return [];
  const count = bytes.readUInt32BE(4);
  const names = [];
  for (let i = 0; i < count && 8 + (i + 1) * 20 <= bytes.length; i += 1) {
    const cpu = bytes.readUInt32BE(8 + i * 20);
    names.push(cpu === CPU_X86_64 ? 'x86_64' : cpu === CPU_ARM64 ? 'arm64' : `cpu-${cpu}`);
  }
  return names.sort();
}

export function checkPin(root) {
  const pin = JSON.parse(readFileSync(resolve(root, 'keychain-helper/pin.json'), 'utf8'));
  if (pin.identifier !== 'com.apphub.keychain-helper') throw new Error(`unexpected identifier ${pin.identifier}`);
  if (pin.protocol !== 1) throw new Error(`unexpected protocol ${pin.protocol}`);
  if (!/^[0-9a-f]{64}$/.test(pin.sha256 ?? '')) throw new Error('pin.json: sha256 must be 64 hex digits');
  for (const arch of ['arm64', 'x86_64']) {
    if (!/^[0-9a-f]{40}$/.test(pin.cdhash?.[arch] ?? '')) throw new Error(`pin.json: cdhash.${arch} must be 40 hex digits`);
  }
  const path = resolve(root, HELPER);
  const bytes = readFileSync(path);
  const sha256 = createHash('sha256').update(bytes).digest('hex');
  if (sha256 !== pin.sha256) throw new Error(`${HELPER} changed: sha256 ${sha256}, pinned ${pin.sha256}`);
  if ((statSync(path).mode & 0o111) === 0) throw new Error(`${HELPER} is not executable`);
  const architectures = fatArchitectures(bytes);
  if (architectures.join(',') !== 'arm64,x86_64') throw new Error(`${HELPER} must be universal (arm64 + x86_64), found [${architectures}]`);
  const config = JSON.parse(readFileSync(resolve(root, 'src-tauri/tauri.conf.json'), 'utf8'));
  const source = config.bundle?.macOS?.files?.[BUNDLE_PATH];
  if (source !== `../${HELPER}`) throw new Error(`tauri.conf.json must copy ../${HELPER} to ${BUNDLE_PATH}`);
  return pin;
}

function main(args) {
  if (args.length !== 1 || args[0] !== '--check') throw new Error('Usage: node scripts/keychain-helper-pin.mjs --check');
  const pin = checkPin(resolve(dirname(fileURLToPath(import.meta.url)), '..'));
  console.log(`Keychain helper ${pin.version} matches pin.json (sha256 ${pin.sha256}, cdhash arm64 ${pin.cdhash.arm64}, x86_64 ${pin.cdhash.x86_64})`);
}

if (process.argv[1] && pathToFileURL(realpathSync(process.argv[1])).href === import.meta.url) {
  try {
    main(process.argv.slice(2));
  } catch (error) {
    console.error(`Keychain helper error: ${error.message}`);
    process.exitCode = 1;
  }
}
