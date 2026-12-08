// Builds testdata/profile: a small Termius-like IndexedDB written by a real LevelDB.
//
// Independent of Bento's reader on purpose: LevelDB itself writes the table (.ldb, snappy) and
// log files, Node's v8.serialize writes the structured clones (with kPadding before two-byte
// strings), and tweetnacl seals the fields. The Rust test `fixture_profile_end_to_end` reads it.
//
// Regenerate (needs network once):
//   cd "$(mktemp -d)" && npm i classic-level tweetnacl && \
//     NODE_PATH="$PWD/node_modules" node <repo>/src-tauri/src/remote/termius/testdata/make-fixture.mjs <repo>/src-tauri/src/remote/termius/testdata/profile
import { createRequire } from 'node:module';
import { rmSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import v8 from 'node:v8';

const require = createRequire(join(process.env.NODE_PATH ?? process.cwd(), 'x.js'));
const { ClassicLevel } = require('classic-level');
const nacl = require('tweetnacl');

const out = process.argv[2];
if (!out) throw new Error('usage: make-fixture.mjs <output dir>');
rmSync(out, { recursive: true, force: true });

/** The profile's localKey: bytes 1, 8, 15, … (the test holds the same value). */
export const KEY = Uint8Array.from({ length: 32 }, (_, i) => (i * 7 + 1) & 0xff);
let nonceCounter = 0;
const seal = text => {
  nonceCounter += 1;
  const nonce = Uint8Array.from({ length: 24 }, (_, i) => (nonceCounter * 31 + i) & 0xff);
  const box = nacl.secretbox(new TextEncoder().encode(text), nonce, KEY);
  return Buffer.concat([Buffer.from([4, 1]), Buffer.from(nonce), Buffer.from(box)]).toString('base64');
};

const varint = n => { const b = []; while (n >= 0x80) { b.push((n & 0x7f) | 0x80); n = Math.floor(n / 128); } b.push(n); return Buffer.from(b); };
const leInt = n => { const b = []; do { b.push(n & 0xff); n = Math.floor(n / 256); } while (n > 0); return b; };
const prefix = (db, store, index) => {
  const d = leInt(db), s = leInt(store), i = leInt(index);
  return Buffer.from([((d.length - 1) << 5) | ((s.length - 1) << 2) | (i.length - 1), ...d, ...s, ...i]);
};
const stringWithLength = text => {
  const units = [...text].flatMap(c => { const u = []; for (let i = 0; i < c.length; i++) u.push(c.charCodeAt(i)); return u; });
  const b = Buffer.alloc(units.length * 2);
  units.forEach((u, i) => b.writeUInt16BE(u, i * 2));
  return Buffer.concat([varint(units.length), b]);
};
const numberKey = n => { const b = Buffer.alloc(9); b[0] = 3; b.writeDoubleLE(n, 1); return b; };
const value = (obj, blinkVersion = 20) => Buffer.concat([
  varint(1), Buffer.from([0xff, blinkVersion]), blinkVersion >= 21 ? Buffer.from([0xfe, ...new Array(12).fill(0)]) : Buffer.alloc(0),
  v8.serialize(obj),
]);

const DBS = { hosts: 300, groups: 2, ssh_configs: 3, ssh_identities: 4, ssh_config_identities: 5, keys: 6, tags: 7, tag_hosts: 8, history_commands: 9 };
const ref = id => ({ id, local_id: id });
const row = (db, localId, obj, blink) => ({ type: 'put', key: Buffer.concat([prefix(DBS[db], 1, 1), numberKey(localId)]), value: value(obj, blink) });

const PEM = '-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW\nQyNTUxOQAAACBmaXh0dXJlLWtleS1ub3QtcmVhbC0wMDAwMDAwMDAwMDAwMAAAAJg=\n-----END OPENSSH PRIVATE KEY-----\n';

const db = new ClassicLevel(out, { keyEncoding: 'buffer', valueEncoding: 'buffer' });
await db.open();
const first = [];
for (const [name, id] of Object.entries(DBS)) {
  first.push({ type: 'put', key: Buffer.concat([prefix(0, 0, 0), Buffer.from([201]), stringWithLength('file__0'), stringWithLength(name)]), value: Buffer.from(leInt(id)) });
}
first.push(
  row('groups', 1, { id: 1, local_id: 1, label: seal('Clients'), ssh_config: ref(21), updated_at: '2024-01-01T00:00:00' }),
  row('groups', 2, { id: 2, local_id: 2, label: seal('Acme'), parent_group: ref(1), updated_at: '2024-01-01T00:00:00' }),
  row('ssh_configs', 20, { id: 20, local_id: 20, port: 2222, identity: ref(30) }),
  row('ssh_configs', 21, { id: 21, local_id: 21, port: 2200 }),
  row('ssh_configs', 24, { id: 24, local_id: 24, identity: ref(32) }),
  row('ssh_config_identities', 50, { id: 50, local_id: 50, ssh_config: ref(21), identity: ref(31) }),
  row('ssh_identities', 30, { id: 30, local_id: 30, label: seal(''), username: seal('deploy'), password: seal(''), ssh_key: ref(40) }),
  row('ssh_identities', 31, { id: 31, local_id: 31, label: seal(''), username: seal('root'), password: seal('pa55 中文') }),
  row('ssh_identities', 32, { id: 32, local_id: 32, label: seal(''), username: seal('ops'), ssh_key: ref(41) }),
  row('keys', 40, { id: 40, local_id: 40, label: seal('fixture ed25519'), private_key: seal(PEM), passphrase: seal(''), public_key: seal('ssh-ed25519 AAAA fixture') }),
  row('keys', 41, { id: 41, local_id: 41, label: seal('Secure Enclave'), private_key: seal(''), passphrase: seal('') }),
  row('tags', 70, { id: 70, local_id: 70, label: seal('web') }),
  row('tags', 71, { id: 71, local_id: 71, label: seal('prod') }),
  row('tag_hosts', 80, { id: 80, local_id: 80, tag: ref(71), host: ref(10) }),
  row('tag_hosts', 81, { id: 81, local_id: 81, tag: ref(70), host: ref(10) }),
  // First generation of host 10; the log below overwrites the same record.
  row('hosts', 10, { id: 10, local_id: 10, note: '旧备注', label: seal('Web old'), address: seal('10.0.0.1'), group: ref(2), ssh_config: ref(20), updated_at: '2024-01-01T00:00:00' }),
  row('hosts', 11, { id: 11, local_id: 11, label: seal('删除我'), address: seal('1.1.1.1'), updated_at: '2024-01-01T00:00:00' }),
  // Created while sync was off: id undefined, local_id only as the record key, packed IPv4.
  row('hosts', 145, { id: undefined, label: seal(''), address: seal('3221226008'), group: { local_id: 1 }, os_name: 'linux' }),
  row('hosts', 13, { id: 13, local_id: 13, label: seal('café-db'), address: seal('db.example.com'), ssh_config: ref(24), updated_at: '2024-01-01T00:00:00' }),
  row('history_commands', 1, { id: 1, command: seal('rm -rf /') }),
);
await db.batch(first);
await db.compactRange(Buffer.alloc(0), Buffer.from([0xff, 0xff, 0xff, 0xff]));

// Second round stays in the write-ahead log: an update, a deletion, a new host (Blink v21).
await db.batch([
  row('hosts', 10, { id: 10, local_id: 10, note: '中文备注，需要跳过 kPadding', label: seal('生产 Web'), address: seal('10.0.0.1'), group: ref(2), ssh_config: ref(20), updated_at: '2024-06-01T00:00:00' }),
  { type: 'del', key: Buffer.concat([prefix(DBS.hosts, 1, 1), numberKey(11)]) },
  row('hosts', 14, { id: 14, local_id: 14, label: seal('新主机'), address: seal('new.example.com'), tags: ['x', 'y'], created: new Date(0) }, 21),
]);
await db.close();
for (const name of readdirSync(out)) if (name === 'LOCK' || name.startsWith('LOG')) rmSync(join(out, name));
console.log(readdirSync(out).join(' '));
