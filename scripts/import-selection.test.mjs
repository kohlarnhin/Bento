import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import {
  checkState, chooseOnlyNew, choiceGroups, filterChoices, importButtonLabel, importCounts, selectionCount, setChoices, toggleAll, toggleChoice,
} from '../src/lib/importSelection.ts';

const choice = (key, extra = {}) => ({ key, exists: false, selectable: true, group: null, text: key, ...extra });
const list = [
  choice('web'), choice('db', { exists: true }), choice('cache', { exists: true }), choice('skipped', { selectable: false }), choice('api'),
];
const none = new Set();

test('Nothing is selected at first and the button says 导入, disabled', () => {
  assert.equal(checkState(list, none), 'none');
  assert.deepEqual(selectionCount(list, none), { chosen: 0, total: 4 }, 'skipped entries are never counted');
  const counts = importCounts(list, none);
  assert.deepEqual(counts, { fresh: 0, updates: 0 });
  assert.equal(importButtonLabel(counts), '导入');
});

test('全选 is tri-state and covers saved hosts but never skipped ones', () => {
  const all = toggleAll(list, none);
  assert.deepEqual([...all].sort(), ['api', 'cache', 'db', 'web']);
  assert.equal(checkState(list, all), 'all');
  assert.deepEqual(importCounts(list, all), { fresh: 2, updates: 2 });
  const some = toggleChoice(all, 'db');
  assert.equal(checkState(list, some), 'some');
  assert.deepEqual([...toggleAll(list, some)].sort(), ['api', 'cache', 'db', 'web'], 'a partly ticked box selects everything');
  assert.deepEqual([...toggleAll(list, all)], [], 'a fully ticked box clears');
  assert.equal(checkState([choice('x', { selectable: false })], new Set(['x'])), 'none');
  assert.equal(checkState([], none), 'none');
});

test('只选新主机 picks exactly the hosts not added yet', () => {
  const picked = chooseOnlyNew(list, new Set(['db']));
  assert.deepEqual([...picked].sort(), ['api', 'web']);
  assert.deepEqual(importCounts(list, picked), { fresh: 2, updates: 0 });
});

test('The button names only the non-zero parts', () => {
  assert.equal(importButtonLabel({ fresh: 3, updates: 0 }), '导入 3 台');
  assert.equal(importButtonLabel({ fresh: 0, updates: 2 }), '更新 2 台');
  assert.equal(importButtonLabel({ fresh: 3, updates: 2 }), '导入 3 台，更新 2 台');
  assert.equal(importButtonLabel({ fresh: 0, updates: 0 }), '导入');
});

test('With a search, 全选 and 只选新主机 act only on what is visible; picks outside stay', () => {
  const hosts = [choice('prod-web', { text: 'prod-web 10.0.0.1' }), choice('prod-db', { exists: true, text: 'prod-db 10.0.0.2' }), choice('test-web', { text: 'test-web 10.0.1.1' })];
  const visible = filterChoices(hosts, 'PROD');
  assert.deepEqual(visible.map(item => item.key), ['prod-web', 'prod-db']);
  const start = new Set(['test-web']);
  const all = toggleAll(visible, start);
  assert.deepEqual([...all].sort(), ['prod-db', 'prod-web', 'test-web']);
  assert.equal(checkState(visible, all), 'all');
  assert.deepEqual([...toggleAll(visible, all)], ['test-web'], 'clearing the result keeps the hidden pick');
  assert.deepEqual([...chooseOnlyNew(visible, new Set(['test-web', 'prod-db']))].sort(), ['prod-web', 'test-web']);
  assert.deepEqual(filterChoices(hosts, 'prod 10.0.0.2').map(item => item.key), ['prod-db'], 'every word must match');
  assert.equal(filterChoices(hosts, '  ').length, 3);
  assert.deepEqual(filterChoices([choice('a', { text: '生产 服务器' })], 'shengchan').map(item => item.key), ['a'], 'pinyin finds Chinese names');
});

test('Termius groups nest and a group box selects the whole group', () => {
  const hosts = [
    choice('a', { group: '生产' }), choice('b', { group: '生产/数据库', exists: true }), choice('c', { group: '生产 / 数据库' }),
    choice('d', { group: '测试' }), choice('e'), choice('f', { group: '生产/数据库', selectable: false }),
  ];
  const groups = choiceGroups(hosts);
  assert.deepEqual(groups.map(group => [group.id, group.depth, group.items.map(item => item.key), group.all.map(item => item.key)]), [
    ['group:测试', 0, ['d'], ['d']],
    ['group:生产', 0, ['a'], ['a', 'b', 'c', 'f']],
    ['group:生产/数据库', 1, ['b', 'c', 'f'], ['b', 'c', 'f']],
    ['ungrouped', 0, ['e'], ['e']],
  ]);
  const parent = groups[1];
  const picked = toggleAll(parent.all, none);
  assert.deepEqual([...picked].sort(), ['a', 'b', 'c'], 'the parent box includes nested groups, skipping what cannot be imported');
  assert.equal(checkState(groups[2].all, picked), 'all');
  const partly = toggleChoice(picked, 'c');
  assert.equal(checkState(parent.all, partly), 'some');
  assert.equal(checkState(groups[2].all, partly), 'some');
  assert.deepEqual([...toggleAll(groups[2].all, partly)].sort(), ['a', 'b', 'c']);
  assert.deepEqual([...toggleAll(parent.all, picked)], [], 'a full group clears');
  assert.equal(choiceGroups([choice('x'), choice('y')]), null, 'no groups, no headings');
  assert.deepEqual(choiceGroups(filterChoices(hosts, 'd')).map(group => group.id), ['group:测试'], 'groups follow the search');
});

test('setChoices adds and removes keys without touching the original', () => {
  const original = new Set(['a']);
  assert.deepEqual([...setChoices(original, ['b', 'c'], true)].sort(), ['a', 'b', 'c']);
  assert.deepEqual([...setChoices(original, ['a'], false)], []);
  assert.deepEqual([...original], ['a']);
});

test('Import dialogs start empty, reset per source and dropped the old update-all switch', () => {
  const source = readFileSync(new URL('../src/components/RemoteHostDialogs.tsx', import.meta.url), 'utf8');
  assert.ok(!source.includes('UpdateExisting') && !source.includes('同时更新已添加') && !source.includes('chooseExisting'));
  assert.ok(!/setChosen\(new Set\(result/u.test(source), 'reading candidates never pre-selects them');
  assert.ok(source.includes("source === 'sshConfig'\n        ? <SshConfigImport"), 'each source is its own pane, so switching starts over');
  assert.match(source, /只选新主机/u);
});
