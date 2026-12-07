import { useCallback, useEffect, useMemo, useRef, useState, type MutableRefObject } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { open, save } from '@tauri-apps/plugin-dialog';
import { ArrowDown, ArrowUp, ChevronRight, Download, File, FilePen, FileUp, Folder, FolderPlus, Link2, Pencil, RefreshCw, Trash2, TriangleAlert, Upload, X } from 'lucide-react';
import { toast } from 'sonner';
import type { SftpConnectResponse, SftpEntry, SftpListing, SftpPrompt, SftpTransferProgress, SshHost } from '../types';
import {
  baseName, breadcrumbs, formatMode, formatModified, formatSize, hostTarget, isDisconnectedError, parentPath, transferPercent,
  uploadConflicts, validateEntryName, visibleEntries,
} from '../lib/remoteHosts';
import { canEdit, entryAction } from '../lib/remoteEditor';
import { cn } from '../lib/utils';
import Button from './ui/button';
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from './ui/dialog';
import { Input } from './ui/input';
import { Switch } from './ui/switch';
import { ActionTooltip } from './ui/tooltip';
import { SidebarMenu } from './SidebarMenu';
import { MotionPresence } from './ui/motion-presence';

const HIDDEN_KEY = 'bento.sftp.showHidden';

/** idle: not connected yet (the list has not been shown). */
export type SftpPhase = 'idle' | 'connecting' | 'prompt' | 'ready' | 'disconnected' | 'error';
type Phase = SftpPhase;

/** What the editor tabs need from the connection the file list owns. */
export interface SftpControls {
  reconnect: () => void;
  markDisconnected: (message: string) => void;
  download: (entry: SftpEntry) => void;
}
interface Transfer {
  id: string;
  name: string;
  direction: 'up' | 'down';
  done: number;
  total: number | null;
  state: 'running' | 'done' | 'error' | 'cancelled';
  error?: string;
}
type Edit =
  | { kind: 'mkdir' }
  | { kind: 'rename'; entry: SftpEntry }
  | { kind: 'delete'; entry: SftpEntry }
  | { kind: 'overwrite'; paths: string[]; names: string[] };

const preventImeSubmit = (event: React.KeyboardEvent) => {
  if (event.key === 'Enter' && (event.nativeEvent.isComposing || event.keyCode === 229)) event.preventDefault();
};

function PromptDialog({ host, prompt, onSubmit, onCancel }: {
  host: SshHost; prompt: SftpPrompt; onSubmit: (value: string) => void; onCancel: () => void;
}) {
  const [value, setValue] = useState('');
  const secret = prompt.kind !== 'hostKey';
  const title = prompt.kind === 'hostKey' ? '首次连接此主机' : prompt.kind === 'password' ? '输入登录密码' : '输入私钥密码短语';
  return <Dialog open onOpenChange={open => { if (!open) onCancel(); }}>
    <DialogContent className="max-w-md" data-sftp-prompt={prompt.kind}>
      <DialogHeader>
        <DialogTitle>{title}</DialogTitle>
        <DialogDescription>{prompt.kind === 'hostKey'
          ? '请核对服务器的主机指纹。确认后会记入 ~/.ssh/known_hosts，ssh 命令也会认可它。'
          : prompt.kind === 'password' ? `${hostTarget(host)} 的密码只在本次运行期间记住，不会写入磁盘。`
          : `私钥 ${prompt.keyPath} 已加密。密码短语只在本次运行期间记住。`}</DialogDescription>
      </DialogHeader>
      <form className="space-y-4" onKeyDown={preventImeSubmit} onSubmit={event => {
        event.preventDefault();
        if (!secret || value) onSubmit(secret ? value : prompt.fingerprint);
      }}>
        {prompt.kind === 'hostKey' ? <dl className="h1-group grid grid-cols-[64px_1fr] gap-x-3 gap-y-2 p-3 text-[12.5px]">
          <dt className="text-muted-foreground">主机</dt><dd className="break-all">{prompt.host}</dd>
          <dt className="text-muted-foreground">类型</dt><dd>{prompt.keyType}</dd>
          <dt className="text-muted-foreground">指纹</dt><dd className="select-text break-all font-mono text-[12px]" data-sftp-fingerprint>{prompt.fingerprint}</dd>
        </dl> : <Input type="password" autoFocus aria-label={title} value={value} onChange={event => setValue(event.target.value)}
          placeholder={prompt.kind === 'password' ? '密码' : '密码短语'} />}
        {secret && prompt.message && <p role="alert" className="text-xs text-destructive">{prompt.message}</p>}
        <div className="flex justify-end gap-2">
          <Button type="button" variant="outline" onClick={onCancel}>取消</Button>
          <Button type="submit" disabled={secret && !value}>{prompt.kind === 'hostKey' ? '信任并连接' : '连接'}</Button>
        </div>
      </form>
    </DialogContent>
  </Dialog>;
}

function EditDialog({ edit, onClose, onConfirm }: { edit: Edit; onClose: () => void; onConfirm: (value: string) => Promise<void> }) {
  const initial = edit.kind === 'rename' ? edit.entry.name : edit.kind === 'mkdir' ? '新建文件夹' : '';
  const [value, setValue] = useState(initial);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    const field = input.current;
    if (!field) return;
    field.focus();
    // Select the name without its extension, like Finder.
    const dot = edit.kind === 'rename' && edit.entry.kind !== 'dir' ? initial.lastIndexOf('.') : -1;
    field.setSelectionRange(0, dot > 0 ? dot : initial.length);
  }, []);
  const naming = edit.kind === 'mkdir' || edit.kind === 'rename';
  const problem = naming ? validateEntryName(value) : null;
  const title = edit.kind === 'mkdir' ? '新建文件夹' : edit.kind === 'rename' ? '重命名'
    : edit.kind === 'delete' ? `删除「${edit.entry.name}」？` : `覆盖 ${edit.names.length} 个同名文件？`;
  const description = edit.kind === 'delete'
    ? edit.entry.kind === 'dir' && !edit.entry.link ? '文件夹及其中的所有内容都会从服务器上删除，无法恢复。' : '文件会从服务器上删除，无法恢复。'
    : edit.kind === 'overwrite' ? `当前文件夹已有：${edit.names.join('、')}。上传会替换这些文件。`
    : edit.kind === 'rename' ? `为「${edit.entry.name}」输入新名称。` : '在当前文件夹中创建。';
  const destructive = edit.kind === 'delete' || edit.kind === 'overwrite';
  return <Dialog open onOpenChange={open => { if (!open && !busy) onClose(); }}>
    <DialogContent className="max-w-sm" hideClose={busy} data-sftp-edit={edit.kind}>
      <DialogHeader><DialogTitle className="break-all">{title}</DialogTitle><DialogDescription className="break-all">{description}</DialogDescription></DialogHeader>
      <form className="space-y-4" onKeyDown={preventImeSubmit} onSubmit={event => {
        event.preventDefault();
        if (busy || problem) return;
        setBusy(true);
        setError('');
        void onConfirm(value.trim()).then(onClose, reason => setError(String(reason))).finally(() => setBusy(false));
      }}>
        {naming && <Input ref={input} aria-label="名称" value={value} maxLength={255} disabled={busy} onChange={event => setValue(event.target.value)} />}
        {(error || (naming && value !== initial && problem)) && <p role="alert" className="break-all text-xs text-destructive">{error || problem}</p>}
        <div className="flex justify-end gap-2">
          <Button type="button" variant="outline" disabled={busy} onClick={onClose}>取消</Button>
          <Button type="submit" variant={destructive ? 'destructive' : 'default'} disabled={busy || !!problem}>
            {busy ? '处理中…' : edit.kind === 'delete' ? '删除' : edit.kind === 'overwrite' ? '覆盖并上传' : edit.kind === 'mkdir' ? '创建' : '重命名'}
          </Button>
        </div>
      </form>
    </DialogContent>
  </Dialog>;
}

export function SftpBrowser({ host, active, onOpenFile, controls, onPhase }: {
  host: SshHost;
  active: boolean;
  onOpenFile?: (entry: SftpEntry) => void;
  controls?: MutableRefObject<SftpControls | null>;
  onPhase?: (phase: SftpPhase, message: string) => void;
}) {
  const hostId = host.id;
  const [phase, setPhase] = useState<Phase>('idle');
  const [prompt, setPrompt] = useState<SftpPrompt | null>(null);
  const [message, setMessage] = useState('');
  const [listing, setListing] = useState<SftpListing | null>(null);
  const [loading, setLoading] = useState(false);
  const [selected, setSelected] = useState<string | null>(null);
  const [showHidden, setShowHidden] = useState(() => {
    try { return localStorage.getItem(HIDDEN_KEY) === 'true'; } catch { return false; }
  });
  const [edit, setEdit] = useState<Edit | null>(null);
  const [menu, setMenu] = useState<{ x: number; y: number; entry: SftpEntry } | null>(null);
  const [transfers, setTransfers] = useState<Transfer[]>([]);
  const [dropping, setDropping] = useState(false);
  const list = useRef<HTMLDivElement>(null);
  const mounted = useRef(true);
  const requested = useRef(0);
  useEffect(() => () => { mounted.current = false; }, []);
  useEffect(() => {
    try { localStorage.setItem(HIDDEN_KEY, String(showHidden)); } catch { /* In-memory fallback. */ }
  }, [showHidden]);

  const fail = useCallback((error: unknown) => {
    if (!mounted.current) return;
    if (isDisconnectedError(error)) {
      setPhase('disconnected');
      setMessage(String(error));
    } else toast.error(String(error));
  }, []);

  /** Shows `path`. A failure keeps the current listing; `quiet` leaves reporting to the caller. */
  const load = useCallback(async (path: string, quiet = false): Promise<unknown> => {
    const request = ++requested.current;
    setLoading(true);
    try {
      const result = await invoke<SftpListing>('sftp_list', { hostId, path });
      if (!mounted.current || request !== requested.current) return null;
      setListing(result);
      setSelected(previous => result.entries.some(entry => entry.path === previous) ? previous : null);
      setPhase('ready');
      return null;
    } catch (error) {
      if (request === requested.current && !quiet) fail(error);
      return error ?? '读取目录失败';
    } finally {
      if (mounted.current && request === requested.current) setLoading(false);
    }
  }, [hostId, fail]);

  const connect = useCallback(async (answer?: { password?: string; passphrase?: string; trustFingerprint?: string }) => {
    setPhase('connecting');
    setPrompt(null);
    setMessage('');
    try {
      const result = await invoke<SftpConnectResponse>('sftp_connect', { hostId, password: null, passphrase: null, trustFingerprint: null, ...answer });
      if (!mounted.current) return;
      if (result.prompt) {
        setPrompt(result.prompt);
        setPhase('prompt');
        return;
      }
      const home = result.home ?? '.';
      // Back to where the user was; that folder may be gone after a reconnect, so fall back to home.
      let error = await load(listing?.path ?? home, true);
      if (error && !isDisconnectedError(error) && listing?.path && listing.path !== home) error = await load(home, true);
      if (error && mounted.current) {
        setPhase('error');
        setMessage(String(error));
      }
    } catch (error) {
      if (!mounted.current) return;
      setPhase('error');
      setMessage(String(error));
    }
  }, [hostId, load, listing?.path]);

  const started = useRef(false);
  useEffect(() => {
    if (!active || started.current) return;
    started.current = true;
    void connect();
  }, [active, connect]);

  useEffect(() => {
    const unlisten = listen<SftpTransferProgress>('sftp-transfer', ({ payload }) => {
      if (payload.hostId !== hostId) return;
      setTransfers(previous => previous.map(item => item.id === payload.transferId && item.state === 'running'
        ? { ...item, done: payload.done, total: payload.total } : item));
    });
    return () => { void unlisten.then(stop => stop()); };
  }, [hostId]);

  const path = listing?.path ?? '';
  const entries = useMemo(() => visibleEntries(listing?.entries ?? [], showHidden), [listing, showHidden]);
  const ready = phase === 'ready' && !!listing;

  const runTransfer = useCallback(async (direction: Transfer['direction'], name: string, run: (id: string) => Promise<unknown>) => {
    const id = crypto.randomUUID();
    setTransfers(previous => [...previous.filter(item => item.state === 'running' || previous.length < 6), { id, name, direction, done: 0, total: null, state: 'running' }]);
    try {
      await run(id);
      setTransfers(previous => previous.map(item => item.id === id ? { ...item, state: 'done', done: item.total ?? item.done } : item));
      return true;
    } catch (error) {
      const cancelled = String(error) === '已取消';
      setTransfers(previous => previous.map(item => item.id === id ? { ...item, state: cancelled ? 'cancelled' : 'error', error: String(error) } : item));
      if (!cancelled) fail(error);
      return false;
    }
  }, [fail]);

  const upload = useCallback(async (paths: string[], dir: string) => {
    for (const local of paths) {
      if (!mounted.current) return;
      await runTransfer('up', baseName(local), id => invoke('sftp_upload', { hostId, transferId: id, local, remoteDir: dir }));
    }
    if (mounted.current) await load(dir);
  }, [hostId, runTransfer, load]);

  const requestUpload = useCallback((paths: string[]) => {
    if (!ready || !paths.length) return;
    const names = uploadConflicts(paths, listing.entries);
    if (names.length) setEdit({ kind: 'overwrite', paths, names });
    else void upload(paths, listing.path);
  }, [ready, listing, upload]);

  const chooseUpload = async () => {
    try {
      const chosen = await open({ multiple: true, directory: false });
      const paths = Array.isArray(chosen) ? chosen : typeof chosen === 'string' ? [chosen] : [];
      requestUpload(paths);
    } catch (error) { toast.error(`选择文件失败：${error}`); }
  };

  const download = async (entry: SftpEntry) => {
    if (entry.kind === 'dir') { toast.info('暂不支持下载文件夹，请进入文件夹后逐个下载文件'); return; }
    try {
      const local = await save({ defaultPath: entry.name, title: `下载「${entry.name}」` });
      if (!local) return;
      const ok = await runTransfer('down', entry.name, id => invoke('sftp_download', { hostId, transferId: id, remote: entry.path, local }));
      if (ok) toast.success(`已下载「${entry.name}」`, { description: local });
    } catch (error) { toast.error(`下载失败：${error}`); }
  };

  const openEntry = (entry: SftpEntry) => {
    const action = entryAction(entry);
    if (action === 'open') void load(entry.path);
    else if (action === 'edit' && onOpenFile) onOpenFile(entry);
    else void download(entry);
  };
  const editable = (entry: SftpEntry) => !!onOpenFile && canEdit(entry);

  useEffect(() => { onPhase?.(phase, message); }, [onPhase, phase, message]);
  const downloadRef = useRef(download);
  downloadRef.current = download;
  useEffect(() => {
    if (!controls) return;
    controls.current = {
      reconnect: () => { void connect(); },
      markDisconnected: text => { if (!mounted.current) return; setPhase('disconnected'); setMessage(text); },
      download: entry => { void downloadRef.current(entry); },
    };
    return () => { controls.current = null; };
  }, [controls, connect]);

  // Finder drops onto the file list upload into the folder being shown.
  const dropState = useRef({ active, ready, requestUpload });
  dropState.current = { active, ready, requestUpload };
  useEffect(() => {
    const unlisten = getCurrentWebview().onDragDropEvent(({ payload }) => {
      const area = list.current?.getBoundingClientRect();
      const { active: visible, ready: usable } = dropState.current;
      if (!area || !visible || !usable || payload.type === 'leave') { setDropping(false); return; }
      const x = payload.position.x / window.devicePixelRatio;
      const y = payload.position.y / window.devicePixelRatio;
      const inside = x >= area.left && x < area.right && y >= area.top && y < area.bottom;
      if (payload.type === 'drop') {
        setDropping(false);
        if (inside && payload.paths.length) dropState.current.requestUpload(payload.paths);
      } else setDropping(inside);
    });
    return () => { void unlisten.then(stop => stop()); };
  }, []);

  const entryMenu = (entry: SftpEntry, x: number, y: number) => {
    setSelected(entry.path);
    setMenu({ x, y, entry });
  };
  const running = transfers.filter(item => item.state === 'running').length;
  const parent = path ? parentPath(path) : null;

  const actionButton = (label: string, icon: React.ReactNode, onClick: () => void, disabled = false, extra?: Record<string, string>) =>
    <ActionTooltip label={label}><Button variant="outline" size="icon-sm" aria-label={label} disabled={disabled} onClick={onClick} {...extra}>{icon}</Button></ActionTooltip>;

  return <div className="sftp-browser" data-sftp-browser={hostId} data-sftp-phase={phase}>
    <div className="sftp-toolbar" data-workspace-content>
      {actionButton('上一级', <ArrowUp />, () => { if (parent) void load(parent); }, !ready || !parent, { 'data-sftp-up': '' })}
      <nav className="sftp-crumbs" aria-label="当前路径">
        {ready && breadcrumbs(path).map((crumb, index, all) => <span key={crumb.path} className="flex min-w-0 items-center">
          {index > 1 && <ChevronRight className="sftp-crumb-separator" aria-hidden="true" />}
          <button type="button" className="sftp-crumb" aria-current={index === all.length - 1 ? 'location' : undefined}
            title={crumb.path} onClick={() => void load(crumb.path)}>{crumb.name}</button>
        </span>)}
      </nav>
      <label className="sftp-hidden-toggle"><span>隐藏文件</span>
        <Switch checked={showHidden} onCheckedChange={setShowHidden} aria-label="显示隐藏文件" data-sftp-hidden-toggle /></label>
      {actionButton('刷新', <RefreshCw className={cn(loading && 'motion-safe:animate-spin')} />, () => { if (phase === 'ready' && listing) void load(path); else void connect(); }, phase === 'connecting', { 'data-sftp-refresh': '' })}
      {actionButton('新建文件夹', <FolderPlus />, () => setEdit({ kind: 'mkdir' }), !ready, { 'data-sftp-mkdir': '' })}
      <Button size="sm" className="gap-1.5" disabled={!ready} onClick={() => { void chooseUpload(); }} data-sftp-upload><Upload />上传</Button>
    </div>

    <div ref={list} className="h1-group sftp-list" data-dropping={dropping || undefined} data-workspace-content>
      {phase === 'ready' && listing ? <>
        <div className="sftp-row sftp-head" role="row">
          <span>名称</span><span className="text-right">大小</span><span>修改时间</span><span>权限</span><span aria-hidden="true" />
        </div>
        <div className="sftp-rows" role="grid" aria-label={`${path} 中的文件`} aria-busy={loading || undefined}>
          {entries.map(entry => {
            const Icon = entry.kind === 'dir' ? Folder : entry.link ? Link2 : File;
            return <div key={entry.path} role="row" tabIndex={0} className="sftp-row sftp-entry" data-selected={selected === entry.path || undefined}
              data-kind={entry.kind} data-sftp-entry={entry.name}
              onClick={() => setSelected(entry.path)} onDoubleClick={() => openEntry(entry)}
              onKeyDown={event => {
                if (event.key === 'Enter') { event.preventDefault(); openEntry(entry); }
                else if ((event.key === 'Backspace' || event.key === 'Delete') && event.metaKey) { event.preventDefault(); setEdit({ kind: 'delete', entry }); }
              }}
              onContextMenu={event => { event.preventDefault(); entryMenu(entry, event.clientX, event.clientY); }}>
              <span className="sftp-name" title={entry.link ? `${entry.name}（链接）` : entry.name}>
                <Icon className="sftp-icon" aria-hidden="true" data-kind={entry.kind} /><span className="truncate">{entry.name}</span>
              </span>
              <span className="text-right tabular-nums">{entry.kind === 'dir' ? '—' : formatSize(entry.size)}</span>
              <span className="tabular-nums">{formatModified(entry.modified)}</span>
              <span className="font-mono text-[11.5px]">{formatMode(entry.permissions, entry.kind, entry.link)}</span>
              <span className="sftp-row-actions">
                {editable(entry) && <button type="button" title="编辑" aria-label={`编辑 ${entry.name}`} data-sftp-edit-entry
                  onClick={event => { event.stopPropagation(); onOpenFile?.(entry); }}><FilePen /></button>}
                {entry.kind !== 'dir' && <button type="button" title="下载" aria-label={`下载 ${entry.name}`} onClick={event => { event.stopPropagation(); void download(entry); }}><Download /></button>}
                <button type="button" title="重命名" aria-label={`重命名 ${entry.name}`} onClick={event => { event.stopPropagation(); setEdit({ kind: 'rename', entry }); }}><Pencil /></button>
                <button type="button" title="删除" aria-label={`删除 ${entry.name}`} onClick={event => { event.stopPropagation(); setEdit({ kind: 'delete', entry }); }}><Trash2 /></button>
              </span>
            </div>;
          })}
          {!entries.length && <p className="sftp-empty">{listing.entries.length ? '只有隐藏文件，打开「隐藏文件」开关可查看' : '此文件夹为空，可拖入文件上传'}</p>}
        </div>
      </> : <div className="sftp-state" role="status">
        {phase === 'idle' || phase === 'connecting' || phase === 'prompt' ? <><RefreshCw className="size-5 text-muted-foreground motion-safe:animate-spin" aria-hidden="true" />
          <p>正在连接 {hostTarget(host)}…</p></>
          : <><TriangleAlert className="size-5 text-muted-foreground" aria-hidden="true" />
            <p className="max-w-lg break-words text-center" data-sftp-error>{message || '已取消连接'}</p>
            <Button size="sm" onClick={() => { void connect(); }} data-sftp-reconnect>重新连接</Button></>}
      </div>}
      {dropping && <div className="sftp-drop" aria-hidden="true"><FileUp className="size-7" /><p>松开以上传到 {path}</p></div>}
    </div>

    {transfers.length > 0 && <section className="h1-group sftp-transfers" aria-label="传输" data-workspace-content>
      <header><span>传输{running ? ` · ${running} 个进行中` : ''}</span>
        {transfers.length > running && <button type="button" className="sftp-clear" onClick={() => setTransfers(previous => previous.filter(item => item.state === 'running'))}>清除已完成</button>}
      </header>
      {transfers.map(item => {
        const percent = transferPercent(item.done, item.total);
        return <div key={item.id} className="sftp-transfer" data-state={item.state} data-sftp-transfer={item.direction}>
          {item.direction === 'up' ? <ArrowUp aria-label="上传" /> : <ArrowDown aria-label="下载" />}
          <span className="min-w-0 flex-1">
            <span className="flex items-baseline gap-2"><span className="truncate">{item.name}</span>
              <small className="ml-auto shrink-0 tabular-nums">{item.state === 'running'
                ? `${formatSize(item.done)}${item.total != null ? ` / ${formatSize(item.total)}` : ''}`
                : item.state === 'done' ? '完成' : item.state === 'cancelled' ? '已取消' : '失败'}</small></span>
            {item.state === 'running' ? <span className="sftp-progress" role="progressbar" aria-valuemin={0} aria-valuemax={100} aria-valuenow={percent ?? undefined}>
              <span style={{ width: `${percent ?? 0}%` }} /></span>
              : item.state === 'error' && <small className="block truncate text-destructive" title={item.error}>{item.error}</small>}
          </span>
          {item.state === 'running' && <button type="button" className="sftp-cancel" aria-label={`取消 ${item.name}`}
            onClick={() => { void invoke('sftp_cancel', { transferId: item.id }); }}><X /></button>}
        </div>;
      })}
    </section>}

    <MotionPresence>{menu && <SidebarMenu x={menu.x} y={menu.y} label={`${menu.entry.name} 操作`} onClose={() => setMenu(null)} items={[
      ...(menu.entry.kind === 'dir' ? [{ label: '打开', icon: <Folder />, onSelect: () => void load(menu.entry.path) }] : [
        ...(editable(menu.entry) ? [{ label: '编辑', icon: <FilePen />, onSelect: () => onOpenFile?.(menu.entry) }] : []),
        { label: '下载…', icon: <Download />, onSelect: () => void download(menu.entry) },
      ]),
      { label: '重命名…', icon: <Pencil />, onSelect: () => setEdit({ kind: 'rename', entry: menu.entry }) },
      { label: '复制路径', icon: <Link2 />, onSelect: () => { void navigator.clipboard.writeText(menu.entry.path).then(() => toast.success('已复制路径'), () => toast.error('复制失败')); } },
      { label: '删除…', icon: <Trash2 />, destructive: true, separatorBefore: true, onSelect: () => setEdit({ kind: 'delete', entry: menu.entry }) },
    ]} />}</MotionPresence>
    <MotionPresence>{prompt && <PromptDialog host={host} prompt={prompt} onCancel={() => { setPrompt(null); setPhase('error'); setMessage('已取消连接'); }}
      onSubmit={value => {
        if (prompt.kind === 'hostKey') void connect({ trustFingerprint: value });
        else if (prompt.kind === 'password') void connect({ password: value });
        else void connect({ passphrase: value });
      }} />}</MotionPresence>
    <MotionPresence>{edit && <EditDialog edit={edit} onClose={() => setEdit(null)} onConfirm={async value => {
      const dir = path;
      try {
        if (edit.kind === 'mkdir') await invoke('sftp_mkdir', { hostId, dir, name: value });
        else if (edit.kind === 'rename') await invoke('sftp_rename', { hostId, path: edit.entry.path, name: value });
        else if (edit.kind === 'delete') await invoke('sftp_remove', { hostId, path: edit.entry.path });
        else { setEdit(null); void upload(edit.paths, dir); return; }
      } catch (error) {
        if (isDisconnectedError(error)) { setEdit(null); fail(error); return; }
        throw error;
      }
      await load(dir);
    }} />}</MotionPresence>
  </div>;
}
