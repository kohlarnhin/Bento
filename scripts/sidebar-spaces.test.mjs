import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import {
  activeHostIds, effectiveSpace, groupPath, hostHeadings, hostNavigation, loadSidebarState, paletteGroups, paletteTarget,
  resolveRemoteModule, savedHostFilter, savedIdSet, savedSpace, SIDEBAR_SPACE_KEY, toggled, withSearch, emptySpaceMemory,
} from '../src/lib/sidebarSpaces.ts';

const host = (id, extra = {}) => ({ id, name: id, address: `${id}.example.com`, port: 22, username: '', auth: 'auto', ...extra });
const storage = (entries = {}) => {
  const map = new Map(Object.entries(entries));
  return { map, getItem: key => map.has(key) ? map.get(key) : null, setItem: (key, value) => map.set(key, String(value)) };
};

test('remote module: decided once from the saved hosts, then only the saved value counts', () => {
  // First launch of v0.6.9: an upgrading user with hosts gets it on, a user without hosts off; both are saved.
  assert.deepEqual(resolveRemoteModule(null, 3), { enabled: true, persist: true });
  assert.deepEqual(resolveRemoteModule(undefined, 0), { enabled: false, persist: true });
  // Not decided while the host list is unknown.
  assert.equal(resolveRemoteModule(null, null), null);
  // Once saved it never changes by itself: deleting every host keeps it on, adding hosts elsewhere keeps it off.
  assert.deepEqual(resolveRemoteModule(true, 0), { enabled: true, persist: false });
  assert.deepEqual(resolveRemoteModule(false, 12), { enabled: false, persist: false });
  assert.deepEqual(resolveRemoteModule(false, null), { enabled: false, persist: false });
});

test('the host space only exists with the module on', () => {
  assert.equal(effectiveSpace('hosts', true), 'hosts');
  assert.equal(effectiveSpace('hosts', false), 'projects');
  assert.equal(effectiveSpace('projects', true), 'projects');
  assert.equal(savedSpace('hosts'), 'hosts');
  for (const value of [null, 'remote', 'ssh', 'Hosts']) assert.equal(savedSpace(value), 'projects');
  assert.equal(savedHostFilter('connected'), 'connected');
  assert.equal(savedHostFilter('remote'), 'all');
});

test('migration: the old 「SSH」 filter becomes the host space and is never read again', () => {
  const store = storage({ 'bento.sidebar.filter': 'remote', 'bento.sidebar.archivedCollapsed': 'false' });
  assert.deepEqual(loadSidebarState(store), { space: 'hosts', projectFilter: 'all', hostFilter: 'all' });
  assert.equal(store.map.get('bento.sidebar.filter'), 'all');
  assert.equal(store.map.get(SIDEBAR_SPACE_KEY), 'hosts');
  // Unrelated sidebar state is untouched.
  assert.equal(store.map.get('bento.sidebar.archivedCollapsed'), 'false');
  // Second launch: nothing left to migrate, the space is simply remembered.
  assert.deepEqual(loadSidebarState(store), { space: 'hosts', projectFilter: 'all', hostFilter: 'all' });
});

test('migration keeps project filters and the remembered space of current users', () => {
  assert.deepEqual(loadSidebarState(storage({ 'bento.sidebar.filter': 'running' })), { space: 'projects', projectFilter: 'running', hostFilter: 'all' });
  assert.deepEqual(loadSidebarState(storage({ 'bento.sidebar.filter': 'pinned', [SIDEBAR_SPACE_KEY]: 'hosts', 'bento.sidebar.hostFilter': 'connected' })),
    { space: 'hosts', projectFilter: 'pinned', hostFilter: 'connected' });
  assert.deepEqual(loadSidebarState(storage()), { space: 'projects', projectFilter: 'all', hostFilter: 'all' });
  // Storage that throws (private mode) falls back to defaults.
  const broken = { getItem() { throw new Error('denied'); }, setItem() { throw new Error('denied'); } };
  assert.deepEqual(loadSidebarState(broken), { space: 'projects', projectFilter: 'all', hostFilter: 'all' });
  assert.deepEqual(loadSidebarState(undefined), { space: 'projects', projectFilter: 'all', hostFilter: 'all' });
});

test('host space without groups or pins is one plain list in saved order', () => {
  const hosts = [host('b'), host('a'), host('c')];
  const headings = hostHeadings(hosts);
  assert.deepEqual(headings.map(heading => [heading.id, heading.name, heading.hosts.map(item => item.id)]), [['ungrouped', '主机', ['b', 'a', 'c']]]);
  assert.deepEqual(hostHeadings([]), []);
});

test('Termius 「父/子」 groups nest under their parent with totals that include children', () => {
  const hosts = [
    host('web', { group: 'Clients/Acme' }), host('plain'), host('api', { group: 'Clients' }),
    host('db', { group: ' Clients / Acme ' }), host('x', { group: 'Clients/Beta/Deep' }), host('prod', { group: 'Prod' }),
  ];
  const headings = hostHeadings(hosts);
  assert.deepEqual(headings.map(heading => [heading.id, heading.depth, heading.total, heading.hosts.map(item => item.id)]), [
    ['group:Clients', 0, 4, ['api']],
    ['group:Clients/Acme', 1, 2, ['web', 'db']],
    ['group:Clients/Beta', 1, 1, []],
    ['group:Clients/Beta/Deep', 2, 1, ['x']],
    ['group:Prod', 0, 1, ['prod']],
    ['ungrouped', 0, 1, ['plain']],
  ]);
  assert.deepEqual(headings[3].ancestors, ['group:Clients', 'group:Clients/Beta']);
  assert.deepEqual(hostNavigation(headings).map(item => item.id), ['api', 'web', 'db', 'x', 'prod', 'plain']);
  assert.deepEqual(groupPath('a//b/ '), ['a', 'b']);
  assert.deepEqual(groupPath(null), []);
});

test('pinned hosts come first once and the 已连接 filter and search narrow every heading', () => {
  const hosts = [host('a', { group: 'G' }), host('b', { group: 'G', username: 'deploy' }), host('c'), host('d', { address: '10.0.0.9' })];
  const pinned = new Set(['b', 'gone']);
  const headings = hostHeadings(hosts, { pinned });
  assert.deepEqual(headings.map(heading => [heading.id, heading.hosts.map(item => item.id)]), [['pinned', ['b']], ['group:G', ['a']], ['ungrouped', ['c', 'd']]]);
  const active = new Set(['a', 'd']);
  assert.deepEqual(hostHeadings(hosts, { pinned, filter: 'connected', active }).map(heading => [heading.id, heading.hosts.map(item => item.id)]),
    [['group:G', ['a']], ['ungrouped', ['d']]]);
  // Search: name, address, user and group.
  assert.deepEqual(hostNavigation(hostHeadings(hosts, { query: ' DEPLOY ' })).map(item => item.id), ['b']);
  assert.deepEqual(hostNavigation(hostHeadings(hosts, { query: '10.0.0' })).map(item => item.id), ['d']);
  assert.deepEqual(hostNavigation(hostHeadings(hosts, { query: 'g' })).map(item => item.id), ['a', 'b']);
  assert.deepEqual(hostHeadings(hosts, { query: 'zzz' }), []);
});

test('each space keeps its own search', () => {
  let memory = withSearch(emptySpaceMemory, 'projects', 'web');
  memory = withSearch(memory, 'hosts', 'tokyo');
  assert.deepEqual(memory, { projects: 'web', hosts: 'tokyo' });
  assert.equal(withSearch(memory, 'hosts', 'tokyo'), memory, 'unchanged searches keep the same object');
  assert.deepEqual(withSearch(memory, 'projects', ''), { projects: '', hosts: 'tokyo' });
  assert.deepEqual(emptySpaceMemory, { projects: '', hosts: '' });
});

test('a host counts as connected with a live terminal or file connection, deleted hosts never', () => {
  const hosts = [host('a'), host('b'), host('c')];
  assert.deepEqual([...activeHostIds(hosts, ['a', 'a', 'gone'], new Set(['c']))].sort(), ['a', 'c']);
  assert.equal(activeHostIds(hosts, [], []).size, 0);
});

test('saved id sets survive bad data and toggle without mutating', () => {
  assert.deepEqual([...savedIdSet('["a","b",3]')], ['a', 'b']);
  assert.equal(savedIdSet('{').size, 0);
  assert.equal(savedIdSet(null).size, 0);
  const before = new Set(['a']);
  assert.deepEqual([...toggled(before, 'b')], ['a', 'b']);
  assert.deepEqual([...toggled(before, 'a')], []);
  assert.deepEqual([...before], ['a']);
});

test('⌘P groups: the current space first, hosts only with the module on, the other space only while typing', () => {
  assert.deepEqual(paletteGroups('projects', true, ''), ['projects']);
  assert.deepEqual(paletteGroups('hosts', true, ''), ['hosts']);
  assert.deepEqual(paletteGroups('projects', true, 'web'), ['projects', 'hosts']);
  assert.deepEqual(paletteGroups('hosts', true, ' web '), ['hosts', 'projects']);
  assert.deepEqual(paletteGroups('projects', false, 'web'), ['projects']);
  assert.deepEqual(paletteGroups('hosts', false, ''), ['projects']);
});

test('⌘P 操作 follow the open host instead of the first project (v0.6.8 bug)', () => {
  const project = { kind: 'project', project: { id: 'first' } };
  const openHost = { kind: 'host', host: { id: 'tokyo' } };
  // Nothing typed, a host is open: actions act on that host, not on the first listed project.
  assert.deepEqual(paletteTarget({ query: '', top: project, current: openHost }), openHost);
  // Typing: the top result.
  assert.deepEqual(paletteTarget({ query: 'fi', top: project, current: openHost }), project);
  // A result the user moved to wins over both.
  const other = { kind: 'host', host: { id: 'other' } };
  assert.deepEqual(paletteTarget({ chosen: other, query: 'fi', top: project, current: openHost }), other);
  // Nothing open yet: the top result.
  assert.deepEqual(paletteTarget({ query: '', top: project, current: null }), project);
  assert.equal(paletteTarget({ query: '', current: null }), null);
});

test('no SSH filter code path is left in the project sidebar, App or palette', () => {
  const sources = ['../src/components/ProjectSidebar.tsx', '../src/App.tsx', '../src/components/QuickSwitcher.tsx', '../src/lib/sidebarModel.ts']
    .map(path => [path, readFileSync(new URL(path, import.meta.url), 'utf8')]);
  for (const [path, source] of sources) {
    assert.doesNotMatch(source, /filter === 'remote'|'remote' \|\||value: 'remote'|sidebarShows|remoteOnly|hostsFirst=/u, path);
  }
  const sidebar = sources[0][1];
  assert.doesNotMatch(sidebar, />SSH</u, 'the project filter bar has no 「SSH」 segment');
});
