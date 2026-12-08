import assert from 'node:assert/strict';
import { test } from 'node:test';
import { hostKeyTitle, issueKey, removalSummary, serverKeyCommand, shortFingerprint, trustLabel } from '../src/lib/hostKey.ts';

test('Each host key problem reads plainly and names its action', () => {
  assert.equal(hostKeyTitle({ kind: 'changed', expected: null }), '这台主机的身份密钥变了');
  assert.equal(hostKeyTitle({ kind: 'unknown', expected: null }), '首次连接，请核对指纹');
  assert.equal(hostKeyTitle({ kind: 'mismatch', expected: 'SHA256:a' }), '服务器出示的指纹与你确认的不一致');
  assert.equal(hostKeyTitle({ kind: 'mismatch', expected: null }), '没能更新主机指纹');
  assert.equal(trustLabel('changed'), '信任新指纹并重连');
  assert.equal(trustLabel('unknown'), '信任并连接');
});

test('The verification command matches the key type', () => {
  assert.equal(serverKeyCommand('ED25519'), 'ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub');
  assert.equal(serverKeyCommand('ECDSA'), 'ssh-keygen -lf /etc/ssh/ssh_host_ecdsa_key.pub');
  assert.equal(serverKeyCommand('RSA'), 'ssh-keygen -lf /etc/ssh/ssh_host_rsa_key.pub');
  assert.equal(serverKeyCommand(null), 'ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub');
});

test('The confirmation says which records go and where the backup is', () => {
  const record = (line, editable = true) => ({ file: '~/.ssh/known_hosts', line, keyType: 'ED25519', fingerprint: 'SHA256:x', editable });
  assert.equal(removalSummary([record(12), record(3)], '~/.ssh/known_hosts'),
    '会从 ~/.ssh/known_hosts 删除这台主机的 2 条旧记录（第 3、12 行），原文件备份为 known_hosts.old，再写入新指纹。');
  assert.equal(removalSummary([record(4, false)], '~/.ssh/known_hosts'), '新指纹会写入 ~/.ssh/known_hosts。');
  assert.equal(removalSummary([], ''), '新指纹会写入 ~/.ssh/known_hosts。');
});

test('Fingerprints shorten without losing their ends', () => {
  const fp = 'SHA256:RoYDG7iAbFlNuUqDR1msxrzIYyMPJEjQT3GHfMAJzaA';
  assert.equal(shortFingerprint(fp), 'SHA256:RoYDG7iAbF…T3GHfMAJzaA'.replace('T3GHfMAJzaA', fp.slice(-10)));
  assert.equal(shortFingerprint('SHA256:short'), 'SHA256:short');
  assert.notEqual(issueKey('h', 1, 's'), issueKey('h', 1, 't'));
});
