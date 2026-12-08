import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  baseName, breadcrumbs, chooseExisting, emptyHostDraft, formatMode, formatModified, formatSize, hostSections, hostTarget, hostToDraft,
  importButtonLabel, importCounts, importSummary, isDisconnectedError, isPermissionError, isRemoteTerminal, isSudoExpired, sudoWriteTitle,
  validateTypedPath, joinRemote, parentPath, parsePort, remoteTerminalId, termiusStats, transferPercent,
  uploadConflicts, validateEntryName, validateHostDraft, visibleEntries,
} from '../src/lib/remoteHosts.ts';

const host = (id, extra = {}) => ({ id, name: id, address: `${id}.example.com`, port: 22, username: '', auth: 'auto', ...extra });
const entry = (name, extra = {}) => ({ name, path: '/srv/' + name, kind: 'file', link: false, size: 1, modified: 0, permissions: 0o644, ...extra });

test('Remote terminals use the ssh: id and targets read like ssh arguments', () => {
  assert.equal(remoteTerminalId('h1'), 'ssh:h1');
  assert.ok(isRemoteTerminal('ssh:h1'));
  assert.ok(!isRemoteTerminal('my-project'));
  assert.equal(hostTarget(host('web')), 'web.example.com');
  assert.equal(hostTarget(host('web', { username: 'root', port: 2222 })), 'root@web.example.com:2222');
  assert.equal(hostTarget(host('v6', { address: '::1', port: 2200 })), '[::1]:2200');
});

test('Host form validation explains each problem before saving', () => {
  const draft = { ...emptyHostDraft(), address: '10.0.0.5' };
  assert.equal(validateHostDraft(draft), null);
  assert.equal(validateHostDraft({ ...draft, address: '  ' }), '请输入主机地址');
  for (const address of ['-oProxyCommand=x', 'root@10.0.0.5', 'a b', 'a/b']) assert.match(validateHostDraft({ ...draft, address }), /主机地址/u);
  assert.equal(validateHostDraft({ ...draft, address: '[::1]' }), null);
  assert.match(validateHostDraft({ ...draft, port: null }), /端口/u);
  assert.match(validateHostDraft({ ...draft, username: '-l' }), /用户名/u);
  assert.match(validateHostDraft({ ...draft, auth: 'key', keyPath: ' ' }), /私钥/u);
  assert.equal(validateHostDraft({ ...draft, auth: 'key', keyPath: '~/.ssh/id_ed25519' }), null);
  assert.match(validateHostDraft({ ...draft, name: 'x'.repeat(61) }), /名称/u);
  assert.deepEqual(hostToDraft(host('db', { group: '生产' })), {
    name: 'db', address: 'db.example.com', port: 22, username: '', auth: 'auto', keyPath: null, configAlias: null, group: '生产',
  });
});

test('Port field accepts blanks as 22 and rejects anything outside 1–65535', () => {
  assert.equal(parsePort(''), 22);
  assert.equal(parsePort(' 2222 '), 2222);
  for (const text of ['0', '65536', '22a', '-1', '1.5']) assert.equal(parsePort(text), null, text);
});

test('Host sections put ungrouped hosts first, sort groups and filter by any field', () => {
  const hosts = [host('a', { group: '生产' }), host('b'), host('c', { group: '测试' }), host('d', { group: '生产', username: 'deploy' })];
  assert.deepEqual(hostSections(hosts).map(section => [section.group, section.hosts.map(item => item.id)]),
    [[null, ['b']], ['测试', ['c']], ['生产', ['a', 'd']]]);
  assert.deepEqual(hostSections(hosts, 'DEPLOY').map(section => section.hosts.map(item => item.id)), [['d']]);
  assert.deepEqual(hostSections(hosts, '测试').map(section => section.group), ['测试']);
  assert.deepEqual(hostSections([], 'x'), []);
});

test('Sizes, permissions and times are compact', () => {
  assert.equal(formatSize(null), '—');
  assert.equal(formatSize(512), '512 B');
  assert.equal(formatSize(1536), '1.5 KB');
  assert.equal(formatSize(1024 * 1024), '1 MB');
  assert.equal(formatSize(250 * 1024 * 1024), '250 MB');
  assert.equal(formatSize(3.25 * 1024 ** 3), '3.3 GB');
  assert.equal(formatMode(0o40755, 'dir'), 'drwxr-xr-x');
  assert.equal(formatMode(0o100640, 'file'), '-rw-r-----');
  assert.equal(formatMode(0o120777, 'dir', true), 'lrwxrwxrwx');
  assert.equal(formatMode(null, 'file'), '—');
  const now = new Date(2026, 11, 7, 12, 0);
  assert.equal(formatModified(new Date(2026, 0, 2, 3, 4).getTime() / 1000, now), '01-02 03:04');
  assert.equal(formatModified(new Date(2024, 5, 9).getTime() / 1000, now), '2024-06-09');
  assert.equal(formatModified(null, now), '—');
});

test('Remote paths: joining, parents and breadcrumbs', () => {
  assert.equal(joinRemote('/', 'etc'), '/etc');
  assert.equal(joinRemote('/home/u', 'a b'), '/home/u/a b');
  assert.equal(parentPath('/home/u'), '/home');
  assert.equal(parentPath('/home/u/'), '/home');
  assert.equal(parentPath('/home'), '/');
  assert.equal(parentPath('/'), null);
  assert.deepEqual(breadcrumbs('/home/u'), [{ name: '/', path: '/' }, { name: 'home', path: '/home' }, { name: 'u', path: '/home/u' }]);
  assert.deepEqual(breadcrumbs('/'), [{ name: '/', path: '/' }]);
});

test('Listing helpers: hidden files, names, upload conflicts and progress', () => {
  const entries = [entry('.env'), entry('app.js'), entry('logs', { kind: 'dir' })];
  assert.deepEqual(visibleEntries(entries, false).map(item => item.name), ['app.js', 'logs']);
  assert.equal(visibleEntries(entries, true).length, 3);
  assert.equal(validateEntryName(' 新建文件夹 '), null);
  for (const name of ['', '.', '..', 'a/b']) assert.ok(validateEntryName(name), name);
  assert.ok(validateEntryName('名'.repeat(90)));
  assert.equal(baseName('/Users/me/Desktop/report.pdf'), 'report.pdf');
  assert.deepEqual(uploadConflicts(['/tmp/app.js', '/tmp/new.txt'], entries), ['app.js']);
  assert.equal(transferPercent(50, 200), 25);
  assert.equal(transferPercent(0, 0), 100);
  assert.equal(transferPercent(10, null), null);
  assert.equal(transferPercent(300, 200), 100);
  assert.ok(isDisconnectedError('连接已断开，请重新连接'));
  assert.ok(!isDisconnectedError('权限不足'));
});

test('Termius import summary counts hosts Bento can save', () => {
  const candidate = (id, extra = {}) => ({ id, importable: true, exists: false, ...extra });
  assert.deepEqual(termiusStats({ candidates: [] }), { hosts: 0, fresh: 0 });
  assert.deepEqual(termiusStats({ candidates: [candidate('a'), candidate('b', { exists: true }), candidate('c', { importable: false })] }), { hosts: 2, fresh: 1 });
});

test('Imports count new and updated hosts and can pick every saved one at once', () => {
  const items = [{ key: 'a', exists: false }, { key: 'b', exists: true }, { key: 'c', exists: true }];
  assert.deepEqual(importCounts(items, new Set(['a'])), { fresh: 1, updates: 0 });
  assert.deepEqual(importCounts(items, new Set(['a', 'b', 'gone'])), { fresh: 1, updates: 1 });
  assert.equal(importButtonLabel({ fresh: 2, updates: 0 }), '导入 2 台主机');
  assert.equal(importButtonLabel({ fresh: 0, updates: 3 }), '更新 3 台主机');
  assert.equal(importButtonLabel({ fresh: 2, updates: 1 }), '导入 2 台，更新 1 台');
  assert.equal(importButtonLabel({ fresh: 0, updates: 0 }), '导入 0 台主机');
  assert.deepEqual([...chooseExisting(new Set(['a']), ['b', 'c'], true)].sort(), ['a', 'b', 'c']);
  assert.deepEqual([...chooseExisting(new Set(['a', 'b']), ['b', 'c'], false)], ['a']);
  const hosts = n => Array.from({ length: n }, (_, i) => host(`h${i}`));
  assert.equal(importSummary({ added: hosts(2), updated: [] }), '已导入 2 台主机');
  assert.equal(importSummary({ added: [], updated: hosts(1) }), '已更新 1 台主机');
  assert.equal(importSummary({ added: hosts(1), updated: hosts(2) }), '已导入 1 台，更新 2 台主机');
  assert.equal(importSummary({ added: [], updated: [] }), '没有需要导入的主机');
});

test('The path bar takes absolute and ~ paths; permission errors offer sudo', () => {
  assert.equal(validateTypedPath('/var/log'), null);
  assert.equal(validateTypedPath('  ~/app '), null);
  assert.equal(validateTypedPath('~'), null);
  assert.equal(validateTypedPath(''), '请输入路径');
  assert.equal(validateTypedPath('etc/nginx'), '请输入以 / 或 ~ 开头的完整路径');
  assert.equal(validateTypedPath('~root'), '请输入以 / 或 ~ 开头的完整路径');
  assert.ok(isPermissionError('权限不足：当前用户无权执行此操作'));
  assert.ok(!isPermissionError('以 root 身份执行也被拒绝'));
  assert.ok(isSudoExpired('sudo 模式已失效（连接已重连或已关闭 sudo 模式），请重新开启'));
  assert.equal(sudoWriteTitle('删除', 1), '以 root 身份删除？');
  assert.equal(sudoWriteTitle('上传', 3), '以 root 身份上传 3 项？');
});
