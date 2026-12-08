import { useState } from 'react';
import { Copy, ShieldAlert, ShieldCheck, ShieldX } from 'lucide-react';
import { toast } from 'sonner';
import type { HostKeyIssue, HostKeyRecord } from '../types';
import { hostKeyTitle, removalSummary, serverKeyCommand, trustLabel } from '../lib/hostKey';
import Button from './ui/button';
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from './ui/dialog';

const RISK = '可能是服务器重装、换了 IP 或更新了密钥，也可能有人在冒充它（中间人攻击）。';

function copy(text: string) {
  void navigator.clipboard.writeText(text).then(() => toast.success('已复制'), () => toast.error('复制失败'));
}

/** The server's fingerprint and the records it would replace. */
export function HostKeyFacts({ kind, keyType, fingerprint, expected, records }: {
  kind: HostKeyIssue['kind']; keyType: string | null; fingerprint: string | null; expected?: string | null; records: HostKeyRecord[];
}) {
  return <dl className="host-key-facts">
    {kind === 'mismatch' && expected && <>
      <dt>你确认的</dt><dd className="host-key-fingerprint">{expected}</dd>
    </>}
    {fingerprint && <>
      <dt>{kind === 'unknown' ? '指纹' : kind === 'mismatch' ? '服务器出示' : '新指纹'}</dt>
      <dd><span className="host-key-fingerprint" data-host-key-fingerprint>{fingerprint}</span>
        {keyType && <span className="host-key-meta">{keyType}</span>}</dd>
    </>}
    {records.length > 0 && <>
      <dt>{records.length > 1 ? `旧记录（${records.length}）` : '旧记录'}</dt>
      <dd><ul className="host-key-records">{records.map(record => <li key={`${record.file}:${record.line}`} data-host-key-record>
        <span className="host-key-fingerprint">{record.fingerprint}</span>
        <span className="host-key-meta">{record.keyType} · {record.file} 第 {record.line} 行{record.editable ? '' : '（不会修改）'}</span>
      </li>)}</ul></dd>
    </>}
  </dl>;
}

/** How to check the fingerprint on the server itself. */
export function VerifyOnServer({ keyType, lead }: { keyType: string | null; lead?: string }) {
  const command = serverKeyCommand(keyType);
  return <div className="host-key-verify">
    <p>{lead ?? '建议先登录服务器控制台，运行下面的命令，确认输出的指纹与上面一致：'}</p>
    <div className="host-key-command"><code>{command}</code>
      <button type="button" title="复制命令" aria-label="复制命令" onClick={() => copy(command)}><Copy aria-hidden="true" /></button></div>
  </div>;
}

function Icon({ kind }: { kind: HostKeyIssue['kind'] }) {
  if (kind === 'unknown') return <ShieldCheck aria-hidden="true" />;
  if (kind === 'mismatch') return <ShieldX aria-hidden="true" />;
  return <ShieldAlert aria-hidden="true" />;
}

function describe(issue: HostKeyIssue): string {
  if (issue.kind === 'changed') return `服务器出示的密钥与 known_hosts 里的记录不一致，ssh 已拒绝连接。${RISK}`;
  if (issue.kind === 'unknown') return issue.fingerprint
    ? '这台主机还没有记录在 known_hosts 中。确认下面的指纹与服务器上的一致后再信任。'
    : '这台主机还没有记录在 known_hosts 中，ssh 已拒绝连接。';
  return issue.expected
    ? '重连时服务器出示的不是你刚才确认的密钥。Bento 已断开连接，没有发送任何密码或密钥，known_hosts 保持原样。请先核实服务器，不要继续连接。'
    : issue.note ?? '更新 known_hosts 时出错，原记录保持不变。';
}

/** Shown above a remote terminal whose ssh refused the host key. */
export function HostKeyBanner({ issue, busy, onTrust, onDismiss }: {
  issue: HostKeyIssue; busy: boolean; onTrust: () => void; onDismiss: () => void;
}) {
  const showNote = issue.note && !(issue.kind === 'mismatch' && !issue.expected);
  return <section className="host-key-banner" role="alert" data-host-key-banner={issue.kind}>
    <header>
      <Icon kind={issue.kind} />
      <div>
        <h2>{hostKeyTitle(issue)}</h2>
        <p className="host-key-host">{issue.host}</p>
      </div>
    </header>
    <p className="host-key-text">{describe(issue)}</p>
    {(issue.fingerprint || issue.records.length > 0) && <HostKeyFacts kind={issue.kind} keyType={issue.keyType} fingerprint={issue.fingerprint}
      expected={issue.expected} records={issue.records} />}
    {issue.fingerprint && <VerifyOnServer keyType={issue.keyType} lead={issue.kind === 'mismatch' ? '可以在服务器控制台运行下面的命令查看它真正的指纹：' : undefined} />}
    {showNote && <p className="host-key-note" data-host-key-note>{issue.note}</p>}
    <div className="host-key-actions">
      <Button size="sm" variant="terminal" disabled={busy} onClick={onDismiss}>{issue.kind === 'mismatch' ? '知道了' : '取消'}</Button>
      {issue.kind !== 'mismatch' && issue.canTrust && <Button size="sm" disabled={busy} onClick={onTrust} data-host-key-trust>
        {busy ? '正在连接…' : trustLabel(issue.kind)}</Button>}
    </div>
  </section>;
}

/** The second confirmation before a changed key is trusted. */
function TrustConfirmBody({ host, fingerprint, keyType, records, userFile, busy, onConfirm, onCancel }: {
  host: string; fingerprint: string; keyType: string | null; records: HostKeyRecord[]; userFile: string; busy: boolean;
  onConfirm: () => void; onCancel: () => void;
}) {
  return <>
    <DialogHeader>
      <DialogTitle>确认信任 {host} 的新指纹？</DialogTitle>
      <DialogDescription>只有在你已经确认服务器确实更换了密钥时才继续。如果拿不准，请先取消并在服务器上核对。</DialogDescription>
    </DialogHeader>
    <div className="host-key-confirm">
      <HostKeyFacts kind="changed" keyType={keyType} fingerprint={fingerprint} records={[]} />
      <p>{removalSummary(records, userFile)}重连时只接受这个指纹，之后的连接照常严格核对。</p>
    </div>
    <div className="flex justify-end gap-2">
      <Button variant="outline" disabled={busy} onClick={onCancel}>取消</Button>
      <Button variant="destructive" disabled={busy} onClick={onConfirm} data-host-key-confirm>{busy ? '正在连接…' : '信任并重连'}</Button>
    </div>
  </>;
}

export function TrustConfirmDialog({ issue, busy, onConfirm, onCancel }: {
  issue: HostKeyIssue; busy: boolean; onConfirm: () => void; onCancel: () => void;
}) {
  return <Dialog open onOpenChange={open => { if (!open && !busy) onCancel(); }}>
    <DialogContent className="max-w-md" hideClose={busy} data-host-key-confirm-dialog>
      <TrustConfirmBody host={issue.host} fingerprint={issue.fingerprint ?? ''} keyType={issue.keyType} records={issue.records}
        userFile={issue.userFile} busy={busy} onConfirm={onConfirm} onCancel={onCancel} />
    </DialogContent>
  </Dialog>;
}

/** The file view's version: a dialog with the same facts, then the same confirmation. */
export function HostKeyChangedDialog({ prompt, onTrust, onCancel }: {
  prompt: { host: string; keyType: string; fingerprint: string; records: HostKeyRecord[]; userFile: string; canTrust: boolean; note: string | null };
  onTrust: () => void; onCancel: () => void;
}) {
  const [confirming, setConfirming] = useState(false);
  return <Dialog open onOpenChange={open => { if (!open) onCancel(); }}>
    <DialogContent className="max-w-lg" data-sftp-prompt="hostKeyChanged" data-host-key-step={confirming ? 'confirm' : 'review'}>
      {confirming
        ? <TrustConfirmBody host={prompt.host} fingerprint={prompt.fingerprint} keyType={prompt.keyType} records={prompt.records}
          userFile={prompt.userFile} busy={false} onConfirm={onTrust} onCancel={() => setConfirming(false)} />
        : <>
          <DialogHeader>
            <DialogTitle className="flex items-center gap-2"><ShieldAlert className="host-key-dialog-icon" aria-hidden="true" />这台主机的身份密钥变了</DialogTitle>
            <DialogDescription className="break-all">{prompt.host} 出示的密钥与 known_hosts 里的记录不一致，已暂停连接。{RISK}</DialogDescription>
          </DialogHeader>
          <div className="host-key-dialog">
            <HostKeyFacts kind="changed" keyType={prompt.keyType} fingerprint={prompt.fingerprint} records={prompt.records} />
            <VerifyOnServer keyType={prompt.keyType} />
            {prompt.note && <p className="host-key-note">{prompt.note}</p>}
          </div>
          <div className="flex justify-end gap-2">
            <Button variant="outline" onClick={onCancel}>取消</Button>
            {prompt.canTrust && <Button onClick={() => setConfirming(true)} data-host-key-trust>信任新指纹并重连</Button>}
          </div>
        </>}
    </DialogContent>
  </Dialog>;
}
