import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  baseName, breadcrumbs, emptyHostDraft, formatMode, formatModified, formatSize, hostTarget, hostToDraft,
  importSummary, isDisconnectedError, isPermissionError, isRemoteTerminal, isSudoExpired, sudoWriteTitle,
  validateTypedPath, joinRemote, parentPath, parsePort, remoteTerminalId, termiusStats, transferPercent,
  validateEntryName, validateHostDraft, visibleEntries, batchName, selectionState, overwriteChoice, filesToCopy,
  treeProgressText, summaryCounts, treeResultText, summaryTitle, hasPermissionFailure, EXISTS_SKIPPED, CONFLICT_LIST_LIMIT,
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

test('Import summaries count added and updated hosts', () => {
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

test('Folder transfers: names, the existing-files choice, progress and results read plainly', () => {
  assert.equal(batchName(['/Users/me/项目 A']), '项目 A');
  assert.equal(batchName(['/Users/me/a.txt', '/Users/me/照片', '/x/b']), '「a.txt」等 3 项');
  assert.equal(batchName([]), '');

  const conflicts = ['site/a.css', 'site/index.html', 'notes.txt'];
  assert.equal(selectionState(3, 3), 'all');
  assert.equal(selectionState(3, 0), 'none');
  assert.equal(selectionState(3, 1), 'some');
  assert.equal(overwriteChoice(conflicts, new Set(conflicts)), null, 'all chosen = overwrite everything');
  assert.deepEqual(overwriteChoice(conflicts, new Set(['notes.txt', 'site/a.css'])), ['site/a.css', 'notes.txt']);
  assert.deepEqual(overwriteChoice(conflicts, new Set()), []);
  const plan = { files: 10, conflicts };
  assert.equal(filesToCopy(plan, null), 10);
  assert.equal(filesToCopy(plan, []), 7);
  assert.equal(filesToCopy(plan, ['notes.txt']), 8);
  assert.ok(CONFLICT_LIST_LIMIT >= 100);

  assert.equal(treeProgressText(undefined, 0, null, true), '正在统计…');
  assert.equal(treeProgressText([42, 0], 0, null, true), '正在统计… 已找到 42 个文件');
  assert.equal(treeProgressText([3, 10], 1536, 4096), '3 / 10 个文件 · 1.5 KB / 4 KB');
  assert.equal(treeProgressText([0, 2], 0, 0), '0 / 2 个文件');

  const base = { files: 8, filesTotal: 10, dirs: 3, bytes: 100, cancelled: false };
  const summary = {
    ...base,
    failed: [{ path: 'a/locked', reason: '权限不足：当前用户无权执行此操作（其中 2 个文件未传输）' }],
    skipped: [{ path: 'a/loop', reason: '指向文件夹的链接，已跳过（不跟随，避免循环）' }, { path: 'a/old.txt', reason: EXISTS_SKIPPED }],
  };
  assert.deepEqual(summaryCounts(summary), { failed: 1, skipped: 1, chosen: 1 });
  assert.equal(treeResultText(summary), '8 个完成，1 个失败');
  assert.equal(treeResultText({ ...summary, failed: [] }), '完成 · 8 个文件');
  assert.equal(treeResultText({ ...summary, cancelled: true }), '已取消 · 完成 8 / 10 个文件');
  assert.equal(summaryTitle('up', summary), '上传完成：8 个成功，1 个失败');
  assert.equal(summaryTitle('down', { ...summary, failed: [] }), '下载完成：8 个文件');
  assert.equal(summaryTitle('down', { ...summary, cancelled: true }), '已取消下载（完成 8 / 10 个文件）');
  assert.ok(hasPermissionFailure(summary));
  assert.ok(!hasPermissionFailure({ failed: [{ path: 'x', reason: '目标位置已有同名文件夹' }] }));
});
