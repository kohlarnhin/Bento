import { useEffect, useMemo, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { homeDir } from '@tauri-apps/api/path';
import { open } from '@tauri-apps/plugin-dialog';
import { FolderOpen } from 'lucide-react';
import type { SshAuthMethod, SshHost, SshHostDraft, SshImportCandidate, SshImportResult, SshImportSource, TermiusScan } from '../types';
import {
  emptyHostDraft, hostTarget, hostToDraft, parsePort, termiusStats, validateHostDraft,
} from '../lib/remoteHosts';
import {
  checkState, chooseOnlyNew, choiceGroups, filterChoices, importButtonLabel, importCounts, selectionCount, SEARCH_THRESHOLD, toggleAll, toggleChoice,
  type CheckState, type ChoiceGroup, type ImportChoice,
} from '../lib/importSelection';
import { cn } from '../lib/utils';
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

/** A checkbox that shows a dash when only some of what it stands for is ticked. */
function TriCheckbox({ state, disabled, onChange, label, className }: {
  state: CheckState; disabled?: boolean; onChange: () => void; label?: string; className?: string;
}) {
  return <input type="checkbox" aria-label={label} className={cn('accent-[hsl(var(--primary))]', className)} checked={state === 'all'}
    aria-checked={state === 'some' ? 'mixed' : state === 'all'} disabled={disabled} data-state={state}
    ref={element => { if (element) element.indeterminate = state === 'some'; }} onChange={onChange} />;
}

/** The search box and the 全选 / 只选新主机 bar above an import list. */
function SelectionBar({ items, visible, chosen, setChosen, query, setQuery, disabled }: {
  items: ImportChoice[]; visible: ImportChoice[]; chosen: ReadonlySet<string>; setChosen: (next: Set<string>) => void;
  query: string; setQuery: (query: string) => void; disabled: boolean;
}) {
  const filtering = query.trim().length > 0;
  const state = checkState(visible, chosen);
  const count = selectionCount(items, chosen);
  const anyNew = visible.some(item => item.selectable && !item.exists);
  return <div className="space-y-2">
    {items.length >= SEARCH_THRESHOLD && <Input aria-label="搜索主机" placeholder="搜索名称、地址或分组" value={query} spellCheck={false}
      autoCapitalize="off" autoCorrect="off" disabled={disabled} onChange={event => setQuery(event.target.value)} data-import-search />}
    <div className="flex items-center gap-2.5 px-3 text-[12px]" data-import-selection>
      <label className="flex cursor-pointer items-center gap-2 has-[:disabled]:cursor-default has-[:disabled]:opacity-55">
        <TriCheckbox state={state} disabled={disabled || !visible.some(item => item.selectable)} onChange={() => setChosen(toggleAll(visible, chosen))}
          label={filtering ? '全选搜索结果' : '全选'} className="mt-0" />
        <span className="font-medium">{filtering ? '全选结果' : '全选'}</span>
      </label>
      <span className="text-muted-foreground tabular-nums" data-import-count>已选 {count.chosen} / 共 {count.total}</span>
      <span className="flex-1" />
      <button type="button" className="-my-1 rounded-md px-2 py-1 text-[12px] font-medium text-foreground hover:bg-[var(--h1-hover)] disabled:cursor-default disabled:text-muted-foreground disabled:opacity-60 disabled:hover:bg-transparent"
        disabled={disabled || !anyNew} onClick={() => setChosen(chooseOnlyNew(visible, chosen))} data-import-only-new>只选新主机</button>
    </div>
  </div>;
}

/** One host in an import list. */
function ChoiceRow({ choice, chosen, disabled, depth = 0, onToggle, title, children }: {
  choice: ImportChoice; chosen: boolean; disabled: boolean; depth?: number; onToggle: () => void; title: string; children?: React.ReactNode;
}) {
  return <label className="flex cursor-pointer items-start gap-3 rounded-lg px-2.5 py-2 hover:bg-[var(--h1-hover)] has-[:disabled]:cursor-default has-[:disabled]:opacity-55"
    style={depth ? { paddingLeft: 10 + depth * 18 } : undefined} data-import-row={choice.key}>
    <input type="checkbox" className="mt-1 accent-[hsl(var(--primary))]" checked={choice.selectable && chosen}
      disabled={!choice.selectable || disabled} onChange={onToggle} />
    <span className="min-w-0 flex-1">
      <span className="block truncate text-[13px] font-medium">{title}{choice.exists && <ExistsTag chosen={chosen} />}</span>
      {children}
    </span>
  </label>;
}

/** A Termius group heading whose checkbox picks the whole group, nested groups included. */
function GroupRow<T extends ImportChoice>({ group, chosen, disabled, onChange }: {
  group: ChoiceGroup<T>; chosen: ReadonlySet<string>; disabled: boolean; onChange: () => void;
}) {
  const count = selectionCount(group.all, chosen);
  return <label className="flex cursor-pointer items-center gap-3 rounded-lg px-2.5 pb-1 pt-2 has-[:disabled]:cursor-default"
    style={group.depth ? { paddingLeft: 10 + group.depth * 18 } : undefined} data-import-group={group.id}>
    <TriCheckbox state={checkState(group.all, chosen)} disabled={disabled || !count.total} onChange={onChange} label={`选择分组 ${group.name}`} />
    <span className="min-w-0 truncate text-[12px] font-semibold text-muted-foreground">{group.name}</span>
    <span className="text-[11px] text-muted-foreground tabular-nums">{count.chosen}/{count.total}</span>
  </label>;
}

interface ImportPaneProps {
  busy: boolean;
  setBusy: (busy: boolean) => void;
  onCancel: () => void;
  onImported: (result: SshImportResult) => void;
}

const noMatch = <p className="p-3 text-xs text-muted-foreground" data-import-no-match>没有匹配的主机。</p>;

function SshConfigImport({ busy: saving, setBusy: setSaving, onCancel, onImported }: ImportPaneProps) {
  const [candidates, setCandidates] = useState<SshImportCandidate[]>();
  // Nothing is ticked at first: the person picks what to import.
  const [chosen, setChosen] = useState<Set<string>>(() => new Set());
  const [query, setQuery] = useState('');
  const [error, setError] = useState('');
  useEffect(() => {
    let active = true;
    void invoke<SshImportCandidate[]>('remote_ssh_config_hosts').then(result => {
      if (!active) return;
      setCandidates(result);
      setChosen(new Set());
    }, reason => { if (active) { setCandidates([]); setError(String(reason)); } });
    return () => { active = false; };
  }, []);
  const choices = useMemo(() => (candidates ?? []).map(item => ({
    key: item.alias, exists: item.exists, selectable: true, item,
    text: [item.alias, item.hostName, item.user ?? '', item.identityFile ?? ''].join(' '),
  })), [candidates]);
  const visible = useMemo(() => filterChoices(choices, query), [choices, query]);
  const counts = importCounts(choices, chosen);
  const submit = () => {
    if ((!counts.fresh && !counts.updates) || saving) return;
    setSaving(true);
    setError('');
    void invoke<SshImportResult>('remote_hosts_import', { aliases: choices.filter(choice => chosen.has(choice.key)).map(choice => choice.key) })
      .then(onImported, reason => setError(String(reason)))
      .finally(() => setSaving(false));
  };
  return <>
    {choices.length > 0 && <SelectionBar items={choices} visible={visible} chosen={chosen} setChosen={setChosen} query={query} setQuery={setQuery} disabled={saving} />}
    <div className="h1-group max-h-[46vh] overflow-y-auto p-1.5" role="group" aria-label="可导入的主机" data-import-source="ssh-config">
      {!candidates ? <p className="p-3 text-xs text-muted-foreground">正在读取 ~/.ssh/config…</p>
        : !candidates.length ? <p className="p-3 text-xs leading-relaxed text-muted-foreground">没有找到可导入的主机。~/.ssh/config 中的具体 Host 条目（不含 * 通配）会出现在这里。</p>
        : !visible.length ? noMatch
        : visible.map(({ item, ...choice }) => <ChoiceRow key={choice.key} choice={choice} chosen={chosen.has(choice.key)} disabled={saving}
          onToggle={() => setChosen(previous => toggleChoice(previous, choice.key))} title={item.alias}>
          <span className="block truncate text-[11.5px] text-muted-foreground">
            {hostTarget({ address: item.hostName, port: item.port ?? 22, username: item.user ?? '' })}
            {item.identityFile && ` · ${item.identityFile}`}
          </span>
          {item.proxy && <span className="block text-[11px] text-muted-foreground">通过跳板机连接：终端可用，文件管理暂不支持</span>}
        </ChoiceRow>)}
    </div>
    {error && <p role="alert" className="text-xs text-destructive">{error}</p>}
    <div className="flex justify-end gap-2">
      <Button variant="outline" disabled={saving} onClick={onCancel}>取消</Button>
      <Button disabled={saving || (!counts.fresh && !counts.updates)} onClick={submit} data-import-submit>{saving ? '导入中…' : importButtonLabel(counts)}</Button>
    </div>
  </>;
}

function TermiusImport({ busy, setBusy, onCancel, onImported }: ImportPaneProps) {
  const [scan, setScan] = useState<TermiusScan>();
  const [phase, setPhase] = useState<'intro' | 'reading' | 'ready'>('intro');
  const [chosen, setChosen] = useState<Set<string>>(() => new Set());
  const [query, setQuery] = useState('');
  const [withPasswords, setWithPasswords] = useState(true);
  const [error, setError] = useState('');
  const read = () => {
    if (busy) return;
    setBusy(true);
    setPhase('reading');
    setError('');
    void invoke<TermiusScan>('remote_termius_scan').then(result => {
      setScan(result);
      // Nothing is ticked at first, also after reading again.
      setChosen(new Set());
      setQuery('');
      setPhase('ready');
    }, reason => { setError(String(reason)); setPhase('intro'); }).finally(() => setBusy(false));
  };
  const choices = useMemo(() => (scan?.candidates ?? []).map(item => ({
    key: item.id, exists: item.exists, selectable: item.importable, group: item.group, item,
    text: [item.name, item.address, item.username, item.group ?? '', ...item.tags].join(' '),
  })), [scan]);
  const visible = useMemo(() => filterChoices(choices, query), [choices, query]);
  const groups = useMemo(() => choiceGroups(visible), [visible]);
  const counts = importCounts(choices, chosen);
  const submit = () => {
    if (!scan || (!counts.fresh && !counts.updates) || busy) return;
    setBusy(true);
    setError('');
    const ids = choices.filter(choice => choice.selectable && chosen.has(choice.key)).map(choice => choice.key);
    void invoke<SshImportResult>('remote_termius_import', { token: scan.token, ids, withPasswords })
      .then(onImported, reason => setError(String(reason)))
      .finally(() => setBusy(false));
  };
  const stats = scan ? termiusStats(scan) : null;
  const row = ({ item, ...choice }: (typeof choices)[number], depth = 0) => <ChoiceRow key={choice.key} choice={choice} chosen={chosen.has(choice.key)}
    disabled={busy} depth={depth} onToggle={() => setChosen(previous => toggleChoice(previous, choice.key))} title={item.name}>
    <span className="block truncate text-[11.5px] text-muted-foreground">
      {hostTarget({ address: item.address, port: item.port, username: item.username })}
      {!groups && item.group && ` · ${item.group}`}
      {item.keyLabel && ` · 私钥 ${item.keyLabel}`}
      {item.hasPassword && ' · 有密码'}
    </span>
    {item.tags.length > 0 && <span className="mt-0.5 flex flex-wrap gap-1">{item.tags.map(tag =>
      <span key={tag} className="rounded bg-[var(--h1-hover)] px-1.5 text-[10.5px] text-muted-foreground">{tag}</span>)}</span>}
    {item.notes.map(note => <span key={note} className="block text-[11px] text-muted-foreground">{note}</span>)}
  </ChoiceRow>;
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
      {choices.length > 0 && <SelectionBar items={choices} visible={visible} chosen={chosen} setChosen={setChosen} query={query} setQuery={setQuery} disabled={busy} />}
      <div className="h1-group max-h-[40vh] overflow-y-auto p-1.5" role="group" aria-label="Termius 中的主机" data-import-source="termius">
        {!choices.length ? <p className="p-3 text-xs text-muted-foreground">Termius 里没有可导入的主机。</p>
          : !visible.length ? noMatch
          : groups ? groups.map(group => <div key={group.id} role="group" aria-label={group.name}>
            <GroupRow group={group} chosen={chosen} disabled={busy} onChange={() => setChosen(previous => toggleAll(group.all, previous))} />
            {group.items.map(item => row(item, group.depth + 1))}
          </div>)
          : visible.map(item => row(item))}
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
        ? <Button disabled={busy || (!counts.fresh && !counts.updates)} onClick={submit} data-import-submit>{busy ? '导入中…' : importButtonLabel(counts)}</Button>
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
