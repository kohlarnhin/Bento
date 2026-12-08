import type { HostKeyIssue, HostKeyRecord } from '../types';

/** The banner / dialog title for a host key problem. */
export function hostKeyTitle(issue: Pick<HostKeyIssue, 'kind' | 'expected'>): string {
  if (issue.kind === 'changed') return '这台主机的身份密钥变了';
  if (issue.kind === 'unknown') return '首次连接，请核对指纹';
  return issue.expected ? '服务器出示的指纹与你确认的不一致' : '没能更新主机指纹';
}

export function trustLabel(kind: HostKeyIssue['kind']): string {
  return kind === 'unknown' ? '信任并连接' : '信任新指纹并重连';
}

/** The command that prints the server's own key fingerprint, run on the server to compare. */
export function serverKeyCommand(keyType: string | null | undefined): string {
  const type = (keyType ?? '').toUpperCase();
  const file = type.startsWith('ECDSA') ? 'ecdsa' : type.startsWith('RSA') ? 'rsa' : type.startsWith('DSA') ? 'dsa' : 'ed25519';
  return `ssh-keygen -lf /etc/ssh/ssh_host_${file}_key.pub`;
}

/** What trusting changes in known_hosts, for the confirmation. */
export function removalSummary(records: HostKeyRecord[], userFile: string): string {
  const own = records.filter(record => record.editable);
  const file = userFile || '~/.ssh/known_hosts';
  const backup = `${file.split('/').pop() || 'known_hosts'}.old`;
  if (own.length === 0) return `新指纹会写入 ${file}。`;
  const lines = own.map(record => record.line).sort((a, b) => a - b).join('、');
  return `会从 ${file} 删除这台主机的 ${own.length} 条旧记录（第 ${lines} 行），原文件备份为 ${backup}，再写入新指纹。`;
}

/** Shortens a fingerprint for tight spots, keeping both ends readable. */
export function shortFingerprint(fingerprint: string, keep = 10): string {
  const body = fingerprint.replace(/^SHA256:/u, '');
  if (body.length <= keep * 2 + 1) return fingerprint;
  return `SHA256:${body.slice(0, keep)}…${body.slice(-keep)}`;
}

/** Identifies the ended terminal session an issue belongs to. */
export function issueKey(hostId: string, slot: number, sessionId: string): string {
  return `${hostId}\n${slot}\n${sessionId}`;
}
