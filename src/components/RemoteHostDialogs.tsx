import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { homeDir } from '@tauri-apps/api/path';
import { open } from '@tauri-apps/plugin-dialog';
import { FolderOpen } from 'lucide-react';
import type { SshAuthMethod, SshHost, SshHostDraft, SshImportCandidate, SshImportResult, SshImportSource, TermiusScan } from '../types';
import {
  chooseExisting, emptyHostDraft, hostTarget, hostToDraft, importButtonLabel, importCounts, parsePort, termiusStats, validateHostDraft,
} from '../lib/remoteHosts';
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
  password: '密码默认不保存：终端由 ssh 询问，文件管理首次连接时询问，本次运行期间记住。从 Termius 导入时可选择把密码存到 macOS 钥匙串，连接时自动使用。',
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

const importSources: { value: SshImportSource; label: string }[] = [
  { value: 'sshConfig', label: 'SSH 配置文件' },
  { value: 'termius', label: 'Termius' },
];

/** Import hosts from ~/.ssh/config or from the local Termius app. */
export function RemoteImportDialog({ initialSource = 'sshConfig', onClose, onImported }: {
  initialSource?: SshImportSource;
  onClose: () => void;
  onImported: (result: SshImportResult) => void;
}) {
  const [source, setSource] = useState<SshImportSource>(initialSource);
  const [busy, setBusy] = useState(false);
  const close = () => {
    if (busy) return;
    void invoke('remote_termius_discard').catch(() => undefined);
    onClose();
  };
  const imported = (result: SshImportResult) => {
    void invoke('remote_termius_discard').catch(() => undefined);
    onImported(result);
  };
  return <Dialog open onOpenChange={open => { if (!open) close(); }}>
    <DialogContent className="max-w-lg" data-remote-import-dialog hideClose={busy}>
      <DialogHeader>
        <DialogTitle>导入主机</DialogTitle>
        <DialogDescription>选择来源，再勾选要添加到 Bento 的主机。导入只读取来源的数据，不会修改它。</DialogDescription>
      </DialogHeader>
      <SegmentedControl<SshImportSource> label="导入来源" options={importSources} value={source} disabled={busy}
        onChange={value => setSource(value)} />
      {source === 'sshConfig'
        ? <SshConfigImport busy={busy} setBusy={setBusy} onCancel={close} onImported={imported} />
        : <TermiusImport busy={busy} setBusy={setBusy} onCancel={close} onImported={imported} />}
    </DialogContent>
  </Dialog>;
}

/** 「已添加」 tag of a saved host in the import list; says it will be updated once it is ticked. */
function ExistsTag({ chosen }: { chosen: boolean }) {
  return <span className="ml-2 text-[11px] font-normal text-muted-foreground" data-import-exists>{chosen ? '已添加 · 将更新' : '已添加'}</span>;
}

/** One switch for every already added host: ticking it updates them all from the source. */
function UpdateExisting({ existing, chosen, disabled, onChange }: {
  existing: string[]; chosen: ReadonlySet<string>; disabled: boolean; onChange: (on: boolean) => void;
}) {
  if (!existing.length) return null;
  const picked = existing.filter(key => chosen.has(key)).length;
  return <label className="flex cursor-pointer items-start gap-2.5 px-0.5 text-[12px]" data-import-update-existing>
    <input type="checkbox" className="mt-0.5 accent-[hsl(var(--primary))]" checked={picked === existing.length} disabled={disabled}
      ref={element => { if (element) element.indeterminate = picked > 0 && picked < existing.length; }}
      onChange={event => onChange(event.target.checked)} />
    <span>同时更新已添加的 {existing.length} 台主机
      <span className="block text-[11px] text-muted-foreground">按来源覆盖地址、端口、用户名、认证方式和分组；Bento 中的名称和排序保持不变。</span>
    </span>
  </label>;
}

interface ImportPaneProps {
  busy: boolean;
  setBusy: (busy: boolean) => void;
  onCancel: () => void;
  onImported: (result: SshImportResult) => void;
}

function SshConfigImport({ busy: saving, setBusy: setSaving, onCancel, onImported }: ImportPaneProps) {
  const [candidates, setCandidates] = useState<SshImportCandidate[]>();
  const [chosen, setChosen] = useState(new Set<string>());
  const [error, setError] = useState('');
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
    void invoke<SshImportResult>('remote_hosts_import', { aliases: [...chosen] })
      .then(onImported, reason => setError(String(reason)))
      .finally(() => setSaving(false));
  };
  const items = (candidates ?? []).map(item => ({ key: item.alias, exists: item.exists }));
  const existing = items.filter(item => item.exists).map(item => item.key);
  return <>
    <UpdateExisting existing={existing} chosen={chosen} disabled={saving} onChange={on => setChosen(previous => chooseExisting(previous, existing, on))} />
    <div className="h1-group max-h-[46vh] overflow-y-auto p-1.5" role="group" aria-label="可导入的主机" data-import-source="ssh-config">
      {!candidates ? <p className="p-3 text-xs text-muted-foreground">正在读取 ~/.ssh/config…</p>
        : !candidates.length ? <p className="p-3 text-xs leading-relaxed text-muted-foreground">没有找到可导入的主机。~/.ssh/config 中的具体 Host 条目（不含 * 通配）会出现在这里。</p>
        : candidates.map(item => <label key={item.alias} className="flex cursor-pointer items-start gap-3 rounded-lg px-2.5 py-2 hover:bg-[var(--h1-hover)] has-[:disabled]:cursor-default has-[:disabled]:opacity-55">
          <input type="checkbox" className="mt-1 accent-[hsl(var(--primary))]" checked={chosen.has(item.alias)}
            disabled={saving} onChange={() => toggle(item.alias)} />
          <span className="min-w-0 flex-1">
            <span className="block truncate text-[13px] font-medium">{item.alias}{item.exists && <ExistsTag chosen={chosen.has(item.alias)} />}</span>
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
      <Button variant="outline" disabled={saving} onClick={onCancel}>取消</Button>
      <Button disabled={saving || !chosen.size} onClick={submit}>{saving ? '导入中…' : importButtonLabel(importCounts(items, chosen))}</Button>
    </div>
  </>;
}

function TermiusImport({ busy, setBusy, onCancel, onImported }: ImportPaneProps) {
  const [scan, setScan] = useState<TermiusScan>();
  const [phase, setPhase] = useState<'intro' | 'reading' | 'ready'>('intro');
  const [chosen, setChosen] = useState(new Set<string>());
  const [withPasswords, setWithPasswords] = useState(true);
  const [error, setError] = useState('');
  const read = () => {
    if (busy) return;
    setBusy(true);
    setPhase('reading');
    setError('');
    void invoke<TermiusScan>('remote_termius_scan').then(result => {
      setScan(result);
      setChosen(new Set(result.candidates.filter(item => item.importable && !item.exists).map(item => item.id)));
      setPhase('ready');
    }, reason => { setError(String(reason)); setPhase('intro'); }).finally(() => setBusy(false));
  };
  const toggle = (id: string) => setChosen(previous => {
    const next = new Set(previous);
    if (next.has(id)) next.delete(id); else next.add(id);
    return next;
  });
  const submit = () => {
    if (!scan || !chosen.size || busy) return;
    setBusy(true);
    setError('');
    void invoke<SshImportResult>('remote_termius_import', { token: scan.token, ids: [...chosen], withPasswords })
      .then(onImported, reason => setError(String(reason)))
      .finally(() => setBusy(false));
  };
  const stats = scan ? termiusStats(scan) : null;
  const items = (scan?.candidates ?? []).filter(item => item.importable).map(item => ({ key: item.id, exists: item.exists }));
  const existing = items.filter(item => item.exists).map(item => item.key);
  return <>
    {phase !== 'ready' || !scan ? <div className="h1-group space-y-2 p-3 text-[12px] leading-relaxed text-muted-foreground" data-import-source="termius">
      <p>Bento 会只读地读取这台 Mac 上 Termius 的本地数据（官网版或 App Store 版），包括主机、分组、用户名、私钥和密码，不会修改 Termius，也不需要关闭它。</p>
      <p className="text-foreground">读取时 macOS 会弹出钥匙串授权框，询问是否允许访问「Termius」的钥匙串项目（Termius 用它加密本地数据），请输入登录密码并点「允许」。</p>
      <p>App Store 版的数据在它的沙盒里，macOS 可能还会询问是否允许 Bento 访问其他 App 的数据。</p>
      {phase === 'reading' && <p role="status" className="text-foreground" data-termius-reading>正在读取…请留意系统弹出的授权框。</p>}
    </div> : <>
      <p className="text-[12px] text-muted-foreground" data-termius-stats>
        {scan.source}：{stats!.hosts} 台主机 · {scan.keys} 个密钥{scan.skipped.length > 0 && ` · 跳过 ${scan.skipped.length} 项`}
      </p>
      {scan.skipped.length > 0 && <details className="rounded-lg border border-card-border px-3 py-2 text-[11.5px] text-muted-foreground" data-termius-skipped>
        <summary className="cursor-pointer select-none">查看跳过的项目及原因</summary>
        <ul className="mt-1.5 list-disc space-y-0.5 pl-4">{scan.skipped.map((reason, index) => <li key={index} className="break-all">{reason}</li>)}</ul>
      </details>}
      <UpdateExisting existing={existing} chosen={chosen} disabled={busy} onChange={on => setChosen(previous => chooseExisting(previous, existing, on))} />
      <div className="h1-group max-h-[40vh] overflow-y-auto p-1.5" role="group" aria-label="Termius 中的主机" data-import-source="termius">
        {!scan.candidates.length ? <p className="p-3 text-xs text-muted-foreground">Termius 里没有可导入的主机。</p>
          : scan.candidates.map(item => <label key={item.id} className="flex cursor-pointer items-start gap-3 rounded-lg px-2.5 py-2 hover:bg-[var(--h1-hover)] has-[:disabled]:cursor-default has-[:disabled]:opacity-55">
            <input type="checkbox" className="mt-1 accent-[hsl(var(--primary))]" checked={item.importable && chosen.has(item.id)}
              disabled={!item.importable || busy} onChange={() => toggle(item.id)} />
            <span className="min-w-0 flex-1">
              <span className="block truncate text-[13px] font-medium">{item.name}{item.exists && <ExistsTag chosen={chosen.has(item.id)} />}</span>
              <span className="block truncate text-[11.5px] text-muted-foreground">
                {hostTarget({ address: item.address, port: item.port, username: item.username })}
                {item.group && ` · ${item.group}`}
                {item.keyLabel && ` · 私钥 ${item.keyLabel}`}
                {item.hasPassword && ' · 有密码'}
              </span>
              {item.tags.length > 0 && <span className="mt-0.5 flex flex-wrap gap-1">{item.tags.map(tag =>
                <span key={tag} className="rounded bg-[var(--h1-hover)] px-1.5 text-[10.5px] text-muted-foreground">{tag}</span>)}</span>}
              {item.notes.map(note => <span key={note} className="block text-[11px] text-muted-foreground">{note}</span>)}
            </span>
          </label>)}
      </div>
      <label className="flex cursor-pointer items-start gap-2.5 px-0.5 text-[12px]">
        <input type="checkbox" className="mt-0.5 accent-[hsl(var(--primary))]" checked={withPasswords} disabled={busy}
          onChange={event => setWithPasswords(event.target.checked)} data-termius-passwords />
        <span>同时导入密码（存到 macOS 钥匙串）
          <span className="block text-[11px] text-muted-foreground">
            {withPasswords ? '密码和私钥密码短语存到钥匙串，连接时自动使用；删除主机时一并删除。' : '不保存密码，连接时再输入。'}
          </span>
        </span>
      </label>
    </>}
    {error && <p role="alert" className="whitespace-pre-line break-all text-xs text-destructive" data-termius-error>{error}</p>}
    <div className="flex justify-end gap-2">
      <Button variant="outline" disabled={busy} onClick={onCancel}>取消</Button>
      {phase === 'ready' && scan
        ? <Button disabled={busy || !chosen.size} onClick={submit}>{busy ? '导入中…' : importButtonLabel(importCounts(items, chosen))}</Button>
        : <Button disabled={busy} onClick={read} data-termius-read>{phase === 'reading' ? '读取中…' : error ? '重新读取' : '读取 Termius 数据'}</Button>}
    </div>
  </>;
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
