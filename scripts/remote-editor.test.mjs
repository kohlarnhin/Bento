import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  canEdit, cursorLabel, detectLanguage, encodingLabel, entryAction, eolLabel, extension, fileName, languageLabels, MAX_EDIT_BYTES,
  suggestsDownload, tabLabels,
} from '../src/lib/remoteEditor.ts';
import { searchHosts } from '../src/lib/remoteHosts.ts';

const file = (name, size = 100, kind = 'file') => ({ name, size, kind });

test('Double-click edits likely text files and downloads the rest', () => {
  assert.equal(entryAction(file('etc', null, 'dir')), 'open');
  for (const name of ['nginx.conf', 'app.py', 'README.md', '.env', 'Dockerfile', 'notes', 'server.log', 'id_ed25519.pub', 'Makefile'])
    assert.equal(entryAction(file(name)), 'edit', name);
  for (const name of ['logo.PNG', 'backup.tar.gz', 'app.jar', 'db.sqlite3', 'lib.so', 'font.woff2', 'report.pdf'])
    assert.equal(entryAction(file(name)), 'download', name);
  assert.equal(entryAction(file('huge.log', MAX_EDIT_BYTES + 1)), 'download');
  assert.equal(entryAction(file('limit.log', MAX_EDIT_BYTES)), 'edit');
  assert.equal(entryAction(file('fifo', 0, 'other')), 'download');
  assert.equal(entryAction(file('current.conf', 10, 'link')), 'edit');
  assert.ok(canEdit(file('photo.png')), 'the menu still offers 编辑; the server-side check decides');
  assert.ok(!canEdit(file('d', null, 'dir')));
  assert.ok(!canEdit(file('big', MAX_EDIT_BYTES + 1)));
});

test('Languages follow the extension, well-known names, nginx folders and shebangs', () => {
  const cases = {
    '/srv/app/index.ts': 'typescript', '/srv/app/App.tsx': 'tsx', '/srv/app/main.js': 'javascript', '/a/b.jsx': 'jsx', '/a/b.mjs': 'javascript',
    '/a/package.json': 'json', '/a/docker-compose.yml': 'yaml', '/a/x.yaml': 'yaml', '/a/Cargo.toml': 'toml', '/a/README.md': 'markdown',
    '/a/manage.py': 'python', '/a/deploy.sh': 'shell', '/home/u/.bashrc': 'shell', '/home/u/.zshrc': 'shell', '/a/main.go': 'go',
    '/a/lib.rs': 'rust', '/a/index.html': 'html', '/a/site.css': 'css', '/a/site.scss': 'css', '/a/pom.xml': 'xml', '/a/q.sql': 'sql',
    '/etc/nginx/nginx.conf': 'nginx', '/etc/nginx/sites-enabled/default.conf': 'nginx', '/etc/nginx/conf.d/api.conf': 'nginx',
    '/etc/mysql/my.cnf': 'ini', '/etc/app/settings.ini': 'ini', '/etc/supervisor/app.conf': 'ini', '/etc/systemd/system/web.service': 'ini',
    '/srv/Dockerfile': 'dockerfile', '/srv/Dockerfile.prod': 'dockerfile', '/srv/api.dockerfile': 'dockerfile',
    '/srv/.env': 'dotenv', '/srv/.env.production': 'dotenv', '/srv/app.env': 'dotenv', '/a/x.lua': 'lua', '/a/Gemfile': 'ruby',
    '/a/fix.patch': 'diff', '/a/notes.txt': 'text', '/a/LICENSE': 'text', '/a/Makefile': 'text',
  };
  for (const [path, language] of Object.entries(cases)) assert.equal(detectLanguage(path), language, path);
  assert.equal(detectLanguage('/usr/local/bin/backup', '#!/usr/bin/env bash'), 'shell');
  assert.equal(detectLanguage('/usr/local/bin/tool', '#!/usr/bin/python3'), 'python');
  assert.equal(detectLanguage('/usr/local/bin/cli', '#!/usr/bin/env node'), 'javascript');
  assert.equal(detectLanguage('/usr/local/bin/x', 'plain'), 'text');
  assert.equal(detectLanguage('/srv/x.py', '#!/bin/sh'), 'python', 'the extension wins over a shebang');
  for (const language of Object.values(cases)) assert.ok(languageLabels[language]);
  assert.equal(languageLabels.text, '纯文本');
});

test('Names, extensions, labels and tab titles', () => {
  assert.equal(fileName('/etc/nginx/nginx.conf'), 'nginx.conf');
  assert.equal(fileName('/etc/'), 'etc');
  assert.equal(extension('.bashrc'), '');
  assert.equal(extension('a.TAR.GZ'), 'gz');
  assert.equal(eolLabel('lf'), 'LF');
  assert.equal(eolLabel('crlf', true), 'CRLF（原为混合）');
  assert.equal(encodingLabel(false), 'UTF-8');
  assert.equal(encodingLabel(true), 'UTF-8 BOM');
  assert.equal(cursorLabel(3, 7), '行 3，列 7');
  assert.deepEqual(tabLabels(['/etc/nginx/nginx.conf', '/srv/app/main.py']), ['nginx.conf', 'main.py']);
  assert.deepEqual(tabLabels(['/etc/nginx/sites-enabled/default', '/etc/nginx/sites-available/default', '/srv/app.py']),
    ['default — sites-enabled', 'default — sites-available', 'app.py']);
  assert.deepEqual(tabLabels(['/a/x/conf/app.ini', '/b/x/conf/app.ini']), ['app.ini — a', 'app.ini — b']);
  assert.ok(suggestsDownload('这是二进制文件，不能用文本编辑器打开，可以下载到本地查看'));
  assert.ok(suggestsDownload('文件不是 UTF-8 编码的文本'));
  assert.ok(suggestsDownload('文件大小 6.0 MB 超过 5 MB，不能在编辑器中打开'));
  assert.ok(!suggestsDownload('权限不足：当前用户无权执行此操作'));
});

test('⌘P finds hosts by name, user@address, group, alias and pinyin', () => {
  const hosts = [
    { id: '1', name: '生产服务器', address: '10.0.0.5', port: 22, username: 'root', auth: 'auto', group: '线上' },
    { id: '2', name: 'web', address: 'web.example.com', port: 2222, username: 'deploy', auth: 'auto', configAlias: 'w1' },
    { id: '3', name: 'staging-web', address: '10.0.1.9', port: 22, username: '', auth: 'auto' },
  ];
  assert.deepEqual(searchHosts(hosts, '').map(match => match.host.id), ['1', '2', '3']);
  assert.deepEqual(searchHosts(hosts, 'web').map(match => match.host.id), ['2', '3'], 'prefix name matches first');
  assert.deepEqual(searchHosts(hosts, 'web')[0].name, [0, 1, 2]);
  assert.deepEqual(searchHosts(hosts, 'deploy@').map(match => match.host.id), ['2']);
  assert.deepEqual(searchHosts(hosts, ':2222')[0].target.length, 5);
  assert.deepEqual(searchHosts(hosts, '线上').map(match => match.host.id), ['1']);
  assert.deepEqual(searchHosts(hosts, 'w1').map(match => match.host.id), ['2']);
  assert.deepEqual(searchHosts(hosts, 'scfwq').map(match => match.host.id), ['1'], 'pinyin initials');
  assert.deepEqual(searchHosts(hosts, 'nothing'), []);
});
