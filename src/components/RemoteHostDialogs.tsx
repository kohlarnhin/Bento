import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { homeDir } from '@tauri-apps/api/path';
import { open } from '@tauri-apps/plugin-dialog';
import { FolderOpen } from 'lucide-react';
import type { SshAuthMethod, SshHost, SshHostDraft, SshImportCandidate } from '../types';
import { emptyHostDraft, hostTarget, hostToDraft, parsePort, validateHostDraft } from '../lib/remoteHosts';
import { hostDocs } from '../lib/remoteEditors';
import Button from './ui/button';
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from './ui/dialog';
import { Input } from './ui/input';
import { Label } from './ui/label';
import { SegmentedControl } from './ui/segmented-control';

const authOptions: { value: SshAuthMethod; label: string }[] = [
  { value: 'auto', label: '自动' },
  { value: 'key', label: '私钥文件' },
  { value: 'password', label: '密码' },
];

const authHints: Record<SshAuthMethod, string> = {
  auto: '依次尝试 ssh-agent 和 ~/.ssh 中的默认密钥，都不行时再询问密码。',
  key: '使用指定的私钥文件登录。私钥有密码短语时会在连接时询问。',
  password: '密码不会保存：终端由 ssh 询问，文件管理首次连接时询问，本次运行期间记住。',
};

const preventImeSubmit = (event: React.KeyboardEvent) => {
  if (event.key === 'Enter' && (event.nativeEvent.isComposing || event.keyCode === 229)) event.preventDefault();
};

export function RemoteHostDialog({ host, groups, onClose, onSaved, onDelete }: {
  host?: SshHost;
  groups: string[];
  onClose: () => void;
  onSaved: (host: SshHost) => void;
  onDelete?: () => void;
}) {
  const [draft, setDraft] = useState<SshHostDraft>(() => host ? hostToDraft(host) : emptyHostDraft());
  const [portText, setPortText] = useState(() => String(host?.port ?? 22));
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const [touched, setTouched] = useState(false);
  const current = { ...draft, port: parsePort(portText) };
  const problem = validateHostDraft(current);
  const update = (changes: Partial<SshHostDraft>) => setDraft(previous => ({ ...previous, ...changes }));

  const chooseKey = async () => {
    try {
      const home = await homeDir().catch(() => undefined);
      const selected = await open({ multiple: false, directory: false, defaultPath: home ? `${home.replace(/\/$/u, '')}/.ssh` : undefined });
      if (typeof selected === 'string') update({ keyPath: home && selected.startsWith(home + '/') ? '~' + selected.slice(home.length) : selected });
    } catch (reason) {
      setError(`选择私钥失败：${reason}`);
    }
  };

  const save = () => {
    setTouched(true);
    if (saving || problem) return;
    setSaving(true);
    setError('');
    void invoke<SshHost>('remote_host_save', { id: host?.id ?? null, draft: current })
      .then(onSaved, reason => setError(String(reason)))
      .finally(() => setSaving(false));
  };

  return <Dialog open onOpenChange={open => { if (!open && !saving) onClose(); }}>
    <DialogContent className="max-w-md" data-remote-host-dialog hideClose={saving}>
      <DialogHeader>
        <DialogTitle>{host ? '编辑远程主机' : '添加远程主机'}</DialogTitle>
        <DialogDescription>保存后可在侧栏一键打开 SSH 终端，或浏览、上传、下载服务器上的文件。</DialogDescription>
      </DialogHeader>
      <form className="space-y-3" onKeyDown={preventImeSubmit} onSubmit={event => { event.preventDefault(); save(); }}>
        <div className="h1-group grid grid-cols-[1fr_88px] gap-x-3 gap-y-3 p-3">
          <div className="col-span-2 space-y-2">
            <Label htmlFor="remote-host-address">主机地址</Label>
            <Input id="remote-host-address" autoFocus={!host} placeholder="例如 203.0.113.7 或 server.example.com" value={draft.address}
              spellCheck={false} autoCapitalize="off" autoCorrect="off" disabled={saving} onChange={event => update({ address: event.target.value })} />
          </div>
          <div className="space-y-2">
            <Label htmlFor="remote-host-user">用户名</Label>
            <Input id="remote-host-user" placeholder="留空则使用本机用户名" value={draft.username} spellCheck={false} autoCapitalize="off"
              autoCorrect="off" disabled={saving} onChange={event => update({ username: event.target.value })} />
          </div>
          <div className="space-y-2">
            <Label htmlFor="remote-host-port">端口</Label>
            <Input id="remote-host-port" inputMode="numeric" placeholder="22" value={portText} disabled={saving}
              onChange={event => setPortText(event.target.value)} />
          </div>
          <div className="col-span-2 space-y-2">
            <Label htmlFor="remote-host-name">名称（可选）</Label>
            <Input id="remote-host-name" placeholder={draft.address.trim() || '侧栏中显示的名称'} value={draft.name} maxLength={60}
              disabled={saving} onChange={event => update({ name: event.target.value })} />
          </div>
        </div>
        <div className="h1-group space-y-2.5 p-3">
          <Label id="remote-host-auth-label">登录方式</Label>
          <SegmentedControl<SshAuthMethod> labelledBy="remote-host-auth-label" options={authOptions} value={draft.auth}
            disabled={saving} onChange={auth => update({ auth })} />
          {draft.auth === 'key' && <div className="flex gap-2">
            <Input aria-label="私钥文件路径" placeholder="~/.ssh/id_ed25519" value={draft.keyPath ?? ''} spellCheck={false}
              disabled={saving} onChange={event => update({ keyPath: event.target.value })} />
            <Button type="button" variant="outline" className="shrink-0" disabled={saving} onClick={() => { void chooseKey(); }}>
              <FolderOpen data-icon="inline-start" />选择…
            </Button>
          </div>}
          <p className="text-[11.5px] leading-relaxed text-muted-foreground">{authHints[draft.auth]}</p>
        </div>
        <div className="h1-group space-y-2 p-3">
          <Label htmlFor="remote-host-group">分组（可选）</Label>
          <Input id="remote-host-group" list="remote-host-groups" placeholder="例如 生产、测试" value={draft.group ?? ''} maxLength={40}
            disabled={saving} onChange={event => update({ group: event.target.value })} />
          <datalist id="remote-host-groups">{groups.map(group => <option key={group} value={group} />)}</datalist>
          {draft.configAlias && <p className="text-[11.5px] leading-relaxed text-muted-foreground">
            来自 ~/.ssh/config 的「{draft.configAlias}」，终端会继续使用其中的设置（如跳板机）。
          </p>}
        </div>
        {(error || (touched && problem)) && <p role="alert" className="text-xs text-destructive">{error || problem}</p>}
        <div className="flex items-center gap-2">
          {host && onDelete && <Button type="button" variant="ghost-destructive" disabled={saving} onClick={onDelete} data-remote-host-delete>删除主机</Button>}
          <span className="flex-1" />
          <Button type="button" variant="outline" disabled={saving} onClick={onClose}>取消</Button>
          <Button type="submit" disabled={saving || (touched && !!problem)}>{saving ? '保存中…' : '保存'}</Button>
        </div>
      </form>
    </DialogContent>
  </Dialog>;
}

export function RemoteImportDialog({ onClose, onImported }: { onClose: () => void; onImported: (hosts: SshHost[]) => void }) {
  const [candidates, setCandidates] = useState<SshImportCandidate[]>();
  const [chosen, setChosen] = useState(new Set<string>());
  const [error, setError] = useState('');
  const [saving, setSaving] = useState(false);
  useEffect(() => {
    let active = true;
    void invoke<SshImportCandidate[]>('remote_ssh_config_hosts').then(result => {
      if (!active) return;
      setCandidates(result);
      setChosen(new Set(result.filter(item => !item.exists).map(item => item.alias)));
    }, reason => { if (active) { setCandidates([]); setError(String(reason)); } });
    return () => { active = false; };
  }, []);
  const toggle = (alias: string) => setChosen(previous => {
    const next = new Set(previous);
    if (next.has(alias)) next.delete(alias); else next.add(alias);
    return next;
  });
  const submit = () => {
    if (!chosen.size || saving) return;
    setSaving(true);
    setError('');
    void invoke<SshHost[]>('remote_hosts_import', { aliases: [...chosen] })
      .then(onImported, reason => setError(String(reason)))
      .finally(() => setSaving(false));
  };
  return <Dialog open onOpenChange={open => { if (!open && !saving) onClose(); }}>
    <DialogContent className="max-w-md" data-remote-import-dialog hideClose={saving}>
      <DialogHeader>
        <DialogTitle>从 ~/.ssh/config 导入</DialogTitle>
        <DialogDescription>选择要添加到 Bento 的主机。导入不会修改你的 SSH 配置文件。</DialogDescription>
      </DialogHeader>
      <div className="h1-group max-h-[46vh] overflow-y-auto p-1.5" role="group" aria-label="可导入的主机">
        {!candidates ? <p className="p-3 text-xs text-muted-foreground">正在读取…</p>
          : !candidates.length ? <p className="p-3 text-xs leading-relaxed text-muted-foreground">没有找到可导入的主机。~/.ssh/config 中的具体 Host 条目（不含 * 通配）会出现在这里。</p>
          : candidates.map(item => <label key={item.alias} className="flex cursor-pointer items-start gap-3 rounded-lg px-2.5 py-2 hover:bg-[var(--h1-hover)] has-[:disabled]:cursor-default has-[:disabled]:opacity-55">
            <input type="checkbox" className="mt-1 accent-[hsl(var(--primary))]" checked={item.exists || chosen.has(item.alias)}
              disabled={item.exists || saving} onChange={() => toggle(item.alias)} />
            <span className="min-w-0 flex-1">
              <span className="block truncate text-[13px] font-medium">{item.alias}{item.exists && <span className="ml-2 text-[11px] font-normal text-muted-foreground">已添加</span>}</span>
              <span className="block truncate text-[11.5px] text-muted-foreground">
                {hostTarget({ address: item.hostName, port: item.port ?? 22, username: item.user ?? '' })}
                {item.identityFile && ` · ${item.identityFile}`}
              </span>
              {item.proxy && <span className="block text-[11px] text-muted-foreground">通过跳板机连接：终端可用，文件管理暂不支持</span>}
            </span>
          </label>)}
      </div>
      {error && <p role="alert" className="text-xs text-destructive">{error}</p>}
      <div className="flex justify-end gap-2">
        <Button variant="outline" disabled={saving} onClick={onClose}>取消</Button>
        <Button disabled={saving || !chosen.size} onClick={submit}>{saving ? '导入中…' : `导入 ${chosen.size} 台主机`}</Button>
      </div>
    </DialogContent>
  </Dialog>;
}

export function RemoteHostDeleteDialog({ host, onClose, onDeleted }: { host: SshHost; onClose: () => void; onDeleted: () => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const unsaved = hostDocs(host.id).filter(doc => doc.dirty);
  return <Dialog open onOpenChange={open => { if (!open && !busy) onClose(); }}>
    <DialogContent className="max-w-sm" data-remote-host-delete-dialog hideClose={busy}>
      <DialogHeader>
        <DialogTitle>删除「{host.name}」？</DialogTitle>
        <DialogDescription>会关闭它的终端和文件连接。服务器上的文件和 ~/.ssh 中的配置都不受影响。</DialogDescription>
      </DialogHeader>
      {unsaved.length > 0 && <p role="alert" className="break-all text-xs text-destructive" data-remote-delete-unsaved>
        有 {unsaved.length} 个文件未保存（{unsaved.map(doc => doc.name).join('、')}），删除后这些修改会丢失。</p>}
      {error && <p role="alert" className="text-xs text-destructive">{error}</p>}
      <div className="flex justify-end gap-2">
        <Button variant="outline" disabled={busy} onClick={onClose}>取消</Button>
        <Button variant="destructive" disabled={busy} onClick={() => {
          setBusy(true);
          void invoke('remote_host_delete', { id: host.id }).then(onDeleted, reason => setError(String(reason))).finally(() => setBusy(false));
        }}>{busy ? '删除中…' : '删除'}</Button>
      </div>
    </DialogContent>
  </Dialog>;
}
