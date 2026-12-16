import { useCallback, useEffect, useMemo, useRef, useState, type MutableRefObject } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { open, save } from '@tauri-apps/plugin-dialog';
import {
  ArrowDown, ArrowUp, ChevronDown, ChevronRight, Download, File, FilePen, FileUp, Folder, FolderPlus, FolderUp, Link2, Pencil, RefreshCw, ShieldAlert,
  TextCursorInput, Trash2, TriangleAlert, Upload, X,
} from 'lucide-react';
import { toast } from 'sonner';
import type {
  SftpConnectResponse, SftpEntry, SftpListing, SftpProblem, SftpPrompt, SftpTransferProgress, SftpTreePlan, SftpTreeSummary, SshHost,
} from '../types';
import {
  CONFLICT_LIST_LIMIT, EXISTS_SKIPPED, baseName, batchName, breadcrumbs, filesToCopy, formatMode, formatModified, formatSize, hasPermissionFailure, hostTarget,
  isDisconnectedError, isPermissionError, joinRemote, overwriteChoice, parentPath, selectionState, sudoWriteTitle, summaryCounts, summaryTitle,
  transferPercent, treeProgressText, treeResultText, validateEntryName, validateTypedPath, visibleEntries,
} from '../lib/remoteHosts';
import { setFilesConnected } from '../lib/remoteSessions';
import { HostKeyChangedDialog } from './HostKeyNotice';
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
  /** Whether sudo mode is on for this connection. */
  sudo: () => boolean;
  /** Turns sudo mode on after the user confirms (and gives a password if needed). */
  requestSudo: () => Promise<boolean>;
  /** In sudo mode, asks before a write as root; outside it, resolves true at once. */
  confirmWrite: (action: string, paths: string[]) => Promise<boolean>;
}
type SudoBegin = { status: 'ready' } | { status: 'password'; message: string | null };
type SudoAsk =
  | { stage: 'confirm' }
  | { stage: 'password'; message: string | null };
interface WriteAsk { action: string; paths: string[]; resolve: (ok: boolean) => void }
interface Transfer {
  id: string;
  name: string;
  direction: 'up' | 'down';
  done: number;
  total: number | null;
  /** preparing: a folder transfer finding out what to copy. partial: finished with failures. */
  state: 'preparing' | 'running' | 'done' | 'partial' | 'error' | 'cancelled';
  error?: string;
  /** Folder transfers. */
  files?: [number, number];
  current?: string;
  scanning?: boolean;
  summary?: SftpTreeSummary;
  /** Runs the same transfer again (offered as a sudo retry when files failed for lack of permission). */
  retry?: () => void;
}
const isActive = (transfer: Transfer) => transfer.state === 'running' || transfer.state === 'preparing';
/** The answer about existing files: the ones to overwrite (null = all), or undefined to cancel. */
type ConflictAnswer = string[] | null | undefined;
interface ConflictAsk { direction: Transfer['direction']; plan: SftpTreePlan; resolve: (answer: ConflictAnswer) => void }
type Edit =
  | { kind: 'mkdir' }
  | { kind: 'rename'; entry: SftpEntry }
  | { kind: 'delete'; entry: SftpEntry };

const preventImeSubmit = (event: React.KeyboardEvent) => {
  if (event.key === 'Enter' && (event.nativeEvent.isComposing || event.keyCode === 229)) event.preventDefault();
};

function PromptDialog({ host, prompt, onSubmit, onCancel }: {
  host: SshHost; prompt: Exclude<SftpPrompt, { kind: 'hostKeyChanged' }>; onSubmit: (value: string) => void; onCancel: () => void;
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
          : host.auth === 'key' ? `私钥 ${prompt.keyPath} 已加密。验证通过后密码短语会保存到钥匙串，下次连接自动填写。`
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
  const title = edit.kind === 'mkdir' ? '新建文件夹' : edit.kind === 'rename' ? '重命名' : `删除「${edit.entry.name}」？`;
  const description = edit.kind === 'delete'
    ? edit.entry.kind === 'dir' && !edit.entry.link ? '文件夹及其中的所有内容都会从服务器上删除，无法恢复。' : '文件会从服务器上删除，无法恢复。'
    : edit.kind === 'rename' ? `为「${edit.entry.name}」输入新名称。` : '在当前文件夹中创建。';
  const destructive = edit.kind === 'delete';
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
            {busy ? '处理中…' : edit.kind === 'delete' ? '删除' : edit.kind === 'mkdir' ? '创建' : '重命名'}
          </Button>
        </div>
      </form>
    </DialogContent>
  </Dialog>;
}

/** Turning on sudo mode: a warning first, then the sudo password when the server needs one. */
function SudoDialog({ host, ask, onConfirm, onPassword, onCancel }: {
  host: SshHost; ask: SudoAsk; onConfirm: () => Promise<void>; onPassword: (password: string, remember: boolean) => Promise<void>; onCancel: () => void;
}) {
  const [password, setPassword] = useState('');
  const [remember, setRemember] = useState(false);
  const [busy, setBusy] = useState(false);
  const run = (work: Promise<void>) => { setBusy(true); void work.finally(() => setBusy(false)); };
  return <Dialog open onOpenChange={open => { if (!open && !busy) onCancel(); }}>
    <DialogContent className="max-w-md" hideClose={busy} data-sftp-sudo={ask.stage}>
      {ask.stage === 'confirm' ? <>
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2"><ShieldAlert className="size-4 text-[var(--sftp-sudo)]" aria-hidden="true" />开启 sudo 模式？</DialogTitle>
          <DialogDescription className="break-words">文件管理会在 {hostTarget(host)} 上通过 sudo 以 root（管理员）身份列目录和读取文件。</DialogDescription>
        </DialogHeader>
        <ul className="h1-group list-disc space-y-1.5 py-2.5 pl-7 pr-3 text-[12.5px] leading-relaxed text-muted-foreground">
          <li>root 可以读取、修改和删除服务器上的任何文件，误改系统文件可能导致服务器无法正常运行或无法登录。</li>
          <li>保存、上传、新建、重命名和删除前，每次都会再请你确认一次操作对象。</li>
          <li>以 root 新建或上传的文件属主是 root；覆盖已有文件时保留原来的属主和权限。</li>
          <li>只对这个文件面板的本次连接有效，断开、重连或离开主机后自动关闭。</li>
        </ul>
        <div className="flex justify-end gap-2">
          <Button variant="outline" disabled={busy} onClick={onCancel}>取消</Button>
          <Button variant="destructive" disabled={busy} onClick={() => run(onConfirm())} data-sftp-sudo-confirm>{busy ? '正在检查 sudo…' : '开启 sudo 模式'}</Button>
        </div>
      </> : <form className="space-y-4" onKeyDown={preventImeSubmit} onSubmit={event => {
        event.preventDefault();
        if (password && !busy) run(onPassword(password, remember));
      }}>
        <DialogHeader>
          <DialogTitle>输入 sudo 密码</DialogTitle>
          <DialogDescription className="break-words">{hostTarget(host)} 的 sudo 需要密码，通常就是登录账号的密码。</DialogDescription>
        </DialogHeader>
        <Input type="password" autoFocus aria-label="sudo 密码" placeholder="密码" value={password} disabled={busy}
          onChange={event => setPassword(event.target.value)} data-sftp-sudo-password />
        <label className="flex cursor-pointer items-center gap-2 text-[12px] text-muted-foreground">
          <input type="checkbox" className="accent-[hsl(var(--primary))]" checked={remember} disabled={busy} onChange={event => setRemember(event.target.checked)} />
          本次运行记住（只保存在内存中，退出 Bento 后清除）
        </label>
        {ask.message && <p role="alert" className="text-xs text-destructive" data-sftp-sudo-error>{ask.message}</p>}
        <div className="flex justify-end gap-2">
          <Button type="button" variant="outline" disabled={busy} onClick={onCancel}>取消</Button>
          <Button type="submit" disabled={busy || !password}>{busy ? '验证中…' : '确定'}</Button>
        </div>
      </form>}
    </DialogContent>
  </Dialog>;
}

/** The per-operation confirmation for a write in sudo mode. */
function WriteConfirmDialog({ ask, onClose }: { ask: WriteAsk; onClose: (ok: boolean) => void }) {
  return <Dialog open onOpenChange={open => { if (!open) onClose(false); }}>
    <DialogContent className="max-w-md" data-sftp-sudo-write={ask.action}>
      <DialogHeader>
        <DialogTitle className="flex items-center gap-2"><ShieldAlert className="size-4 text-[var(--sftp-sudo)]" aria-hidden="true" />{sudoWriteTitle(ask.action, ask.paths.length)}</DialogTitle>
        <DialogDescription>这次{ask.action}会通过 sudo 以 root 身份执行，涉及：</DialogDescription>
      </DialogHeader>
      <ul className="h1-group max-h-48 space-y-1 overflow-y-auto px-3 py-2.5 font-mono text-[12px]" data-sftp-sudo-paths>
        {ask.paths.map(path => <li key={path} className="select-text break-all">{path}</li>)}
      </ul>
      <div className="flex justify-end gap-2">
        <Button variant="outline" onClick={() => onClose(false)}>取消</Button>
        <Button variant="destructive" autoFocus onClick={() => onClose(true)} data-sftp-sudo-write-confirm>以 root 身份{ask.action}</Button>
      </div>
    </DialogContent>
  </Dialog>;
}

/** Files that already exist at the destination: overwrite the ticked ones, keep the rest. */
function ConflictDialog({ ask, onClose }: { ask: ConflictAsk; onClose: (answer: ConflictAnswer) => void }) {
  const { plan, direction } = ask;
  const conflicts = plan.conflicts;
  const single = conflicts.length === 1;
  const pickable = !single && conflicts.length <= CONFLICT_LIST_LIMIT;
  const [chosen, setChosen] = useState<Set<string>>(() => new Set(conflicts));
  const state = selectionState(conflicts.length, chosen.size);
  const all = useRef<HTMLInputElement>(null);
  useEffect(() => { if (all.current) all.current.indeterminate = state === 'some'; }, [state]);
  const where = direction === 'up' ? '服务器上' : '本地';
  const verb = direction === 'up' ? '上传' : '下载';
  const fresh = plan.files - conflicts.length;
  const toggle = (path: string) => setChosen(previous => {
    const next = new Set(previous);
    if (next.has(path)) next.delete(path); else next.add(path);
    return next;
  });
  return <Dialog open onOpenChange={open => { if (!open) onClose(undefined); }}>
    <DialogContent className="max-w-lg" data-sftp-conflicts={conflicts.length}>
      <DialogHeader>
        <DialogTitle className="break-all">{single ? `「${baseName(conflicts[0])}」在${where}已存在` : `${conflicts.length} 个文件在${where}已存在`}</DialogTitle>
        <DialogDescription className="break-words">
          {single ? `${conflicts[0]} 已存在，覆盖会用新文件替换它。` : pickable ? '勾选的文件会被覆盖，未勾选的保留原文件。' : '可以全部覆盖，或全部跳过、保留原文件。'}
          {plan.dirs > 0 ? '同名文件夹会合并，其中已有的其他文件不受影响。' : ''}
          {fresh > 0 ? `另有 ${fresh} 个新文件会直接${verb}。` : ''}
        </DialogDescription>
      </DialogHeader>
      {pickable && <div className="h1-group sftp-conflicts">
        <label className="sftp-conflict sftp-conflict-all">
          <input ref={all} type="checkbox" checked={state === 'all'} onChange={() => setChosen(state === 'all' ? new Set() : new Set(conflicts))} data-sftp-conflict-all />
          <span>全选</span><small className="ml-auto tabular-nums">已选 {chosen.size} / {conflicts.length}</small>
        </label>
        <ul>{conflicts.map(path => <li key={path}><label className="sftp-conflict">
          <input type="checkbox" checked={chosen.has(path)} onChange={() => toggle(path)} data-sftp-conflict={path} />
          <span className="min-w-0 truncate font-mono text-[12px]" title={path}>{path}</span>
        </label></li>)}</ul>
      </div>}
      {!single && !pickable && <ul className="h1-group sftp-conflicts px-3 py-2 font-mono text-[12px]">
        {conflicts.slice(0, 8).map(path => <li key={path} className="truncate py-0.5" title={path}>{path}</li>)}
        <li className="py-0.5 font-sans text-muted-foreground">……共 {conflicts.length} 个</li>
      </ul>}
      <div className="flex justify-end gap-2">
        <Button variant="outline" onClick={() => onClose(undefined)}>取消</Button>
        <Button variant="outline" onClick={() => onClose([])} data-sftp-skip-all>{single ? '跳过' : '全部跳过'}</Button>
        <Button variant="destructive" disabled={chosen.size === 0} onClick={() => onClose(overwriteChoice(conflicts, chosen))} data-sftp-overwrite>
          {single ? '覆盖' : state === 'all' ? '全部覆盖' : `覆盖所选 ${chosen.size} 个`}</Button>
      </div>
    </DialogContent>
  </Dialog>;
}

function ProblemList({ title, items, reasons = true }: { title: string; items: SftpProblem[]; reasons?: boolean }) {
  const shown = items.slice(0, 300);
  return <section className="sftp-summary-section">
    <h3>{title}（{items.length}）</h3>
    <ul className="h1-group sftp-summary-list">
      {shown.map(item => <li key={item.path}>
        <span className="select-text break-all font-mono text-[12px]">{item.path}</span>
        {reasons && <small className="break-words">{item.reason}</small>}
      </li>)}
      {items.length > shown.length && <li><small>另有 {items.length - shown.length} 项未列出</small></li>}
    </ul>
  </section>;
}

/** What a folder transfer left undone, and why. */
function SummaryDialog({ transfer, summary, sudoRetry, onSudo, onClose }: {
  transfer: Transfer; summary: SftpTreeSummary; sudoRetry: boolean; onSudo: () => void; onClose: () => void;
}) {
  const chosen = summary.skipped.filter(item => item.reason === EXISTS_SKIPPED);
  const skipped = summary.skipped.filter(item => item.reason !== EXISTS_SKIPPED);
  const verb = transfer.direction === 'up' ? '上传' : '下载';
  return <Dialog open onOpenChange={open => { if (!open) onClose(); }}>
    <DialogContent className="max-w-lg" data-sftp-summary>
      <DialogHeader>
        <DialogTitle>{summaryTitle(transfer.direction, summary)}</DialogTitle>
        <DialogDescription className="break-all">
          {transfer.name} · {formatSize(summary.bytes)}{summary.dirs ? ` · 新建 ${summary.dirs} 个文件夹` : ''}
        </DialogDescription>
      </DialogHeader>
      <div className="max-h-[52vh] space-y-3 overflow-y-auto">
        {summary.cancelled && <p className="text-[12.5px] text-muted-foreground">已完成的文件保留在目标位置，取消时正在传输的文件没有留下半截。</p>}
        {summary.failed.length > 0 && <ProblemList title="失败" items={summary.failed} />}
        {skipped.length > 0 && <ProblemList title="已跳过" items={skipped} />}
        {chosen.length > 0 && <ProblemList title="已存在，按你的选择保留原文件" items={chosen} reasons={false} />}
      </div>
      {sudoRetry && <p className="text-[12px] text-muted-foreground">用 sudo 以 root 身份重新{verb}时，已传好的文件会再询问一次，选「全部跳过」即可只补传失败的文件。</p>}
      <div className="flex justify-end gap-2">
        {sudoRetry && <Button variant="outline" className="gap-1.5" onClick={onSudo} data-sftp-summary-sudo><ShieldAlert />使用 sudo 重试</Button>}
        <Button onClick={onClose}>好</Button>
      </div>
    </DialogContent>
  </Dialog>;
}

/** The folder each host's file list last showed. The panel unmounts when another host is chosen; coming back opens here, not home. */
const lastPaths = new Map<string, string>();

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
  const [uploadMenu, setUploadMenu] = useState<HTMLElement | null>(null);
  const [conflictAsk, setConflictAsk] = useState<ConflictAsk | null>(null);
  const [summaryOf, setSummaryOf] = useState<string | null>(null);
  const [transfers, setTransfers] = useState<Transfer[]>([]);
  const [dropping, setDropping] = useState(false);
  const [sudo, setSudoState] = useState(false);
  const sudoRef = useRef(false);
  const [sudoAsk, setSudoAsk] = useState<SudoAsk | null>(null);
  const sudoDone = useRef<((ok: boolean) => void) | null>(null);
  const [writeAsk, setWriteAsk] = useState<WriteAsk | null>(null);
  const [pathDraft, setPathDraft] = useState<string | null>(null);
  const [pathError, setPathError] = useState<{ message: string; permission: boolean } | null>(null);
  const pathInput = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const mounted = useRef(true);
  const requested = useRef(0);
  useEffect(() => () => { mounted.current = false; }, []);
  useEffect(() => {
    try { localStorage.setItem(HIDDEN_KEY, String(showHidden)); } catch { /* In-memory fallback. */ }
  }, [showHidden]);

  const setSudo = useCallback((on: boolean) => {
    if (!on && sudoRef.current) void invoke('sftp_sudo_end', { hostId }).catch(() => undefined);
    sudoRef.current = on;
    if (mounted.current) setSudoState(on);
  }, [hostId]);
  // sudo mode is tied to the connection, not the panel: switching to another host and back keeps it (sudo tabs still save as root).

  /** Asks to turn sudo mode on; resolves once it is on (true) or the user gave up (false). */
  const requestSudo = useCallback(() => {
    if (sudoRef.current) return Promise.resolve(true);
    sudoDone.current?.(false);
    return new Promise<boolean>(resolve => {
      sudoDone.current = resolve;
      setSudoAsk({ stage: 'confirm' });
    });
  }, []);
  const finishSudo = (ok: boolean) => {
    setSudoAsk(null);
    const done = sudoDone.current;
    sudoDone.current = null;
    done?.(ok);
  };
  const beginSudo = async (password?: string, remember?: boolean) => {
    try {
      const result = await invoke<SudoBegin>('sftp_sudo_begin', { hostId, password: password ?? null, remember: remember ?? false });
      if (!mounted.current) return;
      if (result.status === 'password') { setSudoAsk({ stage: 'password', message: result.message }); return; }
      setSudo(true);
      toast.success('已开启 sudo 模式', { description: '正在以 root 身份浏览；写入前会逐一确认' });
      finishSudo(true);
    } catch (error) {
      finishSudo(false);
      if (isDisconnectedError(error)) { setPhase('disconnected'); setMessage(String(error)); }
      else toast.error('无法开启 sudo 模式', { description: String(error) });
    }
  };

  const confirmWrite = useCallback((action: string, paths: string[]) => {
    if (!sudoRef.current) return Promise.resolve(true);
    return new Promise<boolean>(resolve => setWriteAsk({ action, paths, resolve }));
  }, []);

  /** A permission error outside sudo mode: offer to retry as root. */
  const offerSudo = useCallback((error: unknown, retry: () => Promise<unknown>) => {
    toast.error('需要管理员权限', {
      description: String(error),
      action: { label: '使用 sudo', onClick: () => {
        void requestSudo().then(ok => ok ? retry() : undefined).catch(reason => toast.error(String(reason)));
      } },
    });
  }, [requestSudo]);

  const fail = useCallback((error: unknown, retry?: () => Promise<unknown>) => {
    if (!mounted.current) return;
    if (isDisconnectedError(error)) {
      setPhase('disconnected');
      setMessage(String(error));
    } else if (retry && !sudoRef.current && isPermissionError(error)) offerSudo(error, retry);
    else toast.error(String(error));
  }, [offerSudo]);

  /** Shows `path`. A failure keeps the current listing; `quiet` leaves reporting to the caller. */
  const load = useCallback(async (path: string, quiet = false): Promise<unknown> => {
    const request = ++requested.current;
    setLoading(true);
    try {
      const result = await invoke<SftpListing>('sftp_list', { hostId, path, sudo: sudoRef.current });
      if (!mounted.current || request !== requested.current) return null;
      setListing(result);
      lastPaths.set(hostId, result.path);
      setSelected(previous => result.entries.some(entry => entry.path === previous) ? previous : null);
      setPhase('ready');
      return null;
    } catch (error) {
      if (request === requested.current && !quiet) fail(error, () => load(path));
      return error ?? '读取目录失败';
    } finally {
      if (mounted.current && request === requested.current) setLoading(false);
    }
  }, [hostId, fail]);

  const connect = useCallback(async (answer?: { password?: string; passphrase?: string; trustFingerprint?: string; replaceFingerprint?: string }) => {
    // A new connection starts outside sudo mode.
    setSudo(false);
    setPhase('connecting');
    setPrompt(null);
    setMessage('');
    try {
      const result = await invoke<SftpConnectResponse>('sftp_connect', { hostId, password: null, passphrase: null, trustFingerprint: null, replaceFingerprint: null, ...answer });
      if (!mounted.current) return;
      if (result.prompt) {
        setPrompt(result.prompt);
        setPhase('prompt');
        return;
      }
      // Reopened on a live connection that is still in sudo mode: keep it.
      if (result.sudo) setSudo(true);
      const home = result.home ?? '.';
      // Back to where the user was (also after switching hosts); that folder may be gone, so fall back to home.
      const previous = listing?.path ?? lastPaths.get(hostId);
      let error = await load(previous ?? home, true);
      if (error && !isDisconnectedError(error) && previous && previous !== home) error = await load(home, true);
      if (error && mounted.current) {
        setPhase('error');
        setMessage(String(error));
      }
    } catch (error) {
      if (!mounted.current) return;
      setPhase('error');
      setMessage(String(error));
    }
  }, [hostId, load, listing?.path, setSudo]);

  const started = useRef(false);
  useEffect(() => {
    if (!active || started.current) return;
    started.current = true;
    void connect();
  }, [active, connect]);

  useEffect(() => {
    const unlisten = listen<SftpTransferProgress>('sftp-transfer', ({ payload }) => {
      if (payload.hostId !== hostId) return;
      setTransfers(previous => previous.map(item => item.id === payload.transferId && isActive(item)
        ? {
          ...item, done: payload.done, total: payload.total, files: payload.files ?? item.files, current: payload.current ?? item.current,
          scanning: !!payload.scanning, state: payload.scanning ? 'preparing' : 'running',
        } : item));
    });
    return () => { void unlisten.then(stop => stop()); };
  }, [hostId]);

  const path = listing?.path ?? '';
  const entries = useMemo(() => visibleEntries(listing?.entries ?? [], showHidden), [listing, showHidden]);
  const ready = phase === 'ready' && !!listing;

  const runTransfer = useCallback(async (direction: Transfer['direction'], name: string, run: (id: string) => Promise<unknown>,
    retry?: () => Promise<unknown>) => {
    const id = crypto.randomUUID();
    setTransfers(previous => [...previous.filter(item => isActive(item) || previous.length < 6), { id, name, direction, done: 0, total: null, state: 'running' }]);
    try {
      await run(id);
      setTransfers(previous => previous.map(item => item.id === id ? { ...item, state: 'done', done: item.total ?? item.done } : item));
      return true;
    } catch (error) {
      const cancelled = String(error) === '已取消';
      setTransfers(previous => previous.map(item => item.id === id ? { ...item, state: cancelled ? 'cancelled' : 'error', error: String(error) } : item));
      if (!cancelled) fail(error, retry);
      return false;
    }
  }, [fail]);

  /** Asks what to do with files that already exist at the destination. */
  const askConflicts = useCallback((direction: Transfer['direction'], plan: SftpTreePlan) =>
    new Promise<ConflictAnswer>(resolve => setConflictAsk({ direction, plan, resolve })), []);

  /** Plans a file/folder transfer, asks about existing files, then runs it. Resolves with its result. */
  const runTree = useCallback(async (direction: Transfer['direction'], name: string, prepare: (id: string) => Promise<SftpTreePlan>,
    retry?: () => void): Promise<{ id: string; summary: SftpTreeSummary } | null> => {
    const id = crypto.randomUUID();
    const patch = (change: Partial<Transfer>) => setTransfers(previous => previous.map(item => item.id === id ? { ...item, ...change } : item));
    setTransfers(previous => [...previous.filter(item => isActive(item) || previous.length < 6),
      { id, name, direction, done: 0, total: null, state: 'preparing', scanning: true }]);
    try {
      const plan = await prepare(id);
      if (!mounted.current) return null;
      let overwrite: string[] | null = null;
      if (plan.conflicts.length) {
        const answer = await askConflicts(direction, plan);
        if (answer === undefined) {
          void invoke('sftp_tree_discard', { transferId: id }).catch(() => undefined);
          patch({ state: 'cancelled', scanning: false });
          return null;
        }
        overwrite = answer;
      }
      patch({ state: 'running', scanning: false, done: 0, total: plan.bytes, files: [0, filesToCopy(plan, overwrite)], current: undefined });
      const summary = await invoke<SftpTreeSummary>('sftp_tree_run', { hostId, transferId: id, overwrite });
      patch({
        state: summary.cancelled ? 'cancelled' : summaryCounts(summary).failed ? 'partial' : 'done',
        summary, retry, files: [summary.files, summary.filesTotal], done: summary.bytes, current: undefined,
      });
      return { id, summary };
    } catch (error) {
      const cancelled = String(error) === '已取消';
      patch({ state: cancelled ? 'cancelled' : 'error', error: String(error), scanning: false });
      if (!cancelled) fail(error, retry ? async () => retry() : undefined);
      return null;
    }
  }, [hostId, askConflicts, fail]);

  /** One toast for a finished transfer; details are a click away when something was left out. */
  const report = useCallback((id: string, direction: Transfer['direction'], label: string, summary: SftpTreeSummary, where: string) => {
    const counts = summaryCounts(summary);
    const verb = direction === 'up' ? '上传' : '下载';
    const details = { label: '查看详情', onClick: () => setSummaryOf(id) };
    if (summary.cancelled) {
      toast.info(`已取消${verb}${label}`, { description: `完成 ${summary.files} / ${summary.filesTotal} 个文件，已完成的保留`, action: details });
    } else if (counts.failed || counts.skipped) {
      const parts = [counts.failed ? `${counts.failed} 项失败` : '', counts.skipped ? `${counts.skipped} 项已跳过` : ''].filter(Boolean);
      toast.warning(summaryTitle(direction, summary), { description: `${parts.join('，')}，可查看原因`, action: details });
    } else if (!summary.files && counts.chosen) {
      toast.info(`没有${verb}文件`, { description: `已跳过 ${counts.chosen} 个同名文件` });
    } else {
      const parts = [`${summary.files} 个文件`, counts.chosen ? `跳过 ${counts.chosen} 个同名文件` : '', where].filter(Boolean);
      toast.success(`已${verb}${label}`, { description: parts.join(' · ') });
    }
  }, []);

  const pathRef = useRef('');
  pathRef.current = listing?.path ?? '';
  const startUpload = useCallback(async (paths: string[], dir: string): Promise<void> => {
    if (!paths.length) return;
    if (!(await confirmWrite('上传', paths.map(local => joinRemote(dir, baseName(local)))))) return;
    const asRoot = sudoRef.current;
    const name = batchName(paths);
    const result = await runTree('up', name,
      transferId => invoke<SftpTreePlan>('sftp_upload_prepare', { hostId, transferId, paths, remoteDir: dir, sudo: asRoot }),
      asRoot ? undefined : () => { void startUploadRef.current(paths, dir); });
    if (!mounted.current || !result) return;
    if (pathRef.current === dir) await load(dir);
    report(result.id, 'up', paths.length > 1 ? name : `「${name}」`, result.summary, dir);
  }, [hostId, runTree, report, load, confirmWrite]);
  const startUploadRef = useRef(startUpload);
  startUploadRef.current = startUpload;

  /** Files and folders chosen or dropped from Finder go into the folder being shown. */
  const requestUpload = useCallback((paths: string[]) => {
    if (!ready || !paths.length) return;
    void startUpload(paths, listing.path);
  }, [ready, listing, startUpload]);

  const chooseUpload = async (directory: boolean) => {
    try {
      const chosen = await open({ multiple: true, directory, title: directory ? '选择要上传的文件夹' : '选择要上传的文件' });
      const paths = Array.isArray(chosen) ? chosen : typeof chosen === 'string' ? [chosen] : [];
      requestUpload(paths);
    } catch (error) { toast.error(`选择${directory ? '文件夹' : '文件'}失败：${error}`); }
  };

  /** A remote folder, with everything in it, into a local folder the user picks. */
  const downloadFolder = async (entry: SftpEntry, chosen?: string): Promise<void> => {
    try {
      const picked = chosen ?? await open({ directory: true, multiple: false, canCreateDirectories: true, title: `选择「${entry.name}」的保存位置` });
      const local = typeof picked === 'string' ? picked : null;
      if (!local) return;
      const asRoot = sudoRef.current;
      const result = await runTree('down', entry.name,
        transferId => invoke<SftpTreePlan>('sftp_download_prepare', { hostId, transferId, remote: entry.path, localDir: local, sudo: asRoot }),
        asRoot ? undefined : () => { void downloadRef.current(entry, local); });
      if (result && mounted.current) report(result.id, 'down', `「${entry.name}」`, result.summary, `${local.replace(/\/+$/u, '')}/${entry.name}`);
    } catch (error) { toast.error(`下载失败：${error}`); }
  };

  const download = async (entry: SftpEntry, chosen?: string): Promise<void> => {
    if (entry.kind === 'dir') { await downloadFolder(entry, chosen); return; }
    try {
      const local = chosen ?? await save({ defaultPath: entry.name, title: `下载「${entry.name}」` });
      if (!local) return;
      const asRoot = sudoRef.current;
      const ok = await runTransfer('down', entry.name, id => invoke('sftp_download', { hostId, transferId: id, remote: entry.path, local, sudo: asRoot }),
        asRoot ? undefined : () => download(entry, local));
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
  useEffect(() => { if (phase === 'disconnected' || phase === 'error') setSudo(false); }, [phase, setSudo]);
  // The sidebar's 已连接 filter and the dot on 「主机」 count a host with a live file connection.
  useEffect(() => {
    if (phase === 'ready') setFilesConnected(hostId, true);
    else if (phase === 'disconnected' || phase === 'error') setFilesConnected(hostId, false);
  }, [phase, hostId]);
  const downloadRef = useRef(download);
  downloadRef.current = download;
  useEffect(() => {
    if (!controls) return;
    controls.current = {
      reconnect: () => { void connect(); },
      markDisconnected: text => { if (!mounted.current) return; setPhase('disconnected'); setMessage(text); },
      download: entry => { void downloadRef.current(entry); },
      sudo: () => sudoRef.current,
      requestSudo,
      confirmWrite,
    };
    return () => { controls.current = null; };
  }, [controls, connect, requestSudo, confirmWrite]);

  /** Runs a write; outside sudo mode a permission error offers to run it again as root. */
  const write = async (action: string, paths: string[], run: (asRoot: boolean) => Promise<unknown>, dir: string) => {
    if (!(await confirmWrite(action, paths))) return;
    const asRoot = sudoRef.current;
    try {
      await run(asRoot);
    } catch (error) {
      if (!asRoot && isPermissionError(error)) {
        offerSudo(error, async () => {
          if (!(await confirmWrite(action, paths))) return;
          try { await run(true); } catch (reason) { fail(reason); return; }
          await load(dir);
        });
        return;
      }
      throw error;
    }
    await load(dir);
  };

  const toggleSudo = () => {
    if (!sudoRef.current) {
      // Show the current folder as root once sudo mode is on.
      void requestSudo().then(ok => { if (ok && listing) void load(listing.path); });
      return;
    }
    setSudo(false);
    toast.info('已关闭 sudo 模式');
    if (!listing) return;
    // Back to the login user's view; a folder only root could read falls back to its parent.
    void load(listing.path, true).then(error => {
      if (!error) return;
      if (isDisconnectedError(error)) { fail(error); return; }
      void load('~');
    });
  };

  const startPathEdit = () => {
    if (!ready) return;
    setPathError(null);
    setPathDraft(path);
    requestAnimationFrame(() => { pathInput.current?.focus(); pathInput.current?.select(); });
  };
  const goToPath = async () => {
    if (pathDraft === null) return;
    const problem = validateTypedPath(pathDraft);
    if (problem) { setPathError({ message: problem, permission: false }); return; }
    const error = await load(pathDraft.trim(), true);
    if (!mounted.current) return;
    if (!error) { setPathDraft(null); setPathError(null); return; }
    if (isDisconnectedError(error)) { setPathDraft(null); fail(error); return; }
    setPathError({ message: String(error), permission: !sudoRef.current && isPermissionError(error) });
    pathInput.current?.focus();
  };
  // ⌘L edits the path, like a browser's address bar.
  const pathEdit = useRef(startPathEdit);
  pathEdit.current = startPathEdit;
  useEffect(() => {
    if (!active) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.metaKey && !event.ctrlKey && !event.altKey && !event.shiftKey && event.key.toLowerCase() === 'l') {
        event.preventDefault();
        pathEdit.current();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [active]);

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
  const running = transfers.filter(isActive).length;
  const parent = path ? parentPath(path) : null;
  const summaryTransfer = transfers.find(item => item.id === summaryOf);

  const actionButton = (label: string, icon: React.ReactNode, onClick: () => void, disabled = false, extra?: Record<string, string>) =>
    <ActionTooltip label={label}><Button variant="outline" size="icon-sm" aria-label={label} disabled={disabled} onClick={onClick} {...extra}>{icon}</Button></ActionTooltip>;

  return <div className="sftp-browser" data-sftp-browser={hostId} data-sftp-phase={phase} data-sftp-sudo-mode={sudo || undefined}>
    <div className="sftp-toolbar" data-workspace-content>
      {actionButton('上一级', <ArrowUp />, () => { if (parent) void load(parent); }, !ready || !parent, { 'data-sftp-up': '' })}
      {pathDraft !== null ? <div className="sftp-path-edit">
        <Input ref={pathInput} className="sftp-path-input" aria-label="前往路径" value={pathDraft} spellCheck={false} autoComplete="off"
          aria-invalid={pathError ? true : undefined} placeholder="/etc/nginx 或 ~/app" data-sftp-path-input
          onChange={event => { setPathDraft(event.target.value); setPathError(null); }}
          onKeyDown={event => {
            if (event.key === 'Enter' && !(event.nativeEvent.isComposing || event.keyCode === 229)) { event.preventDefault(); void goToPath(); }
            else if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); setPathDraft(null); setPathError(null); }
          }}
          onBlur={event => {
            // Clicking 使用 sudo in the error keeps the field open.
            if (event.relatedTarget instanceof HTMLElement && event.relatedTarget.closest('.sftp-path-edit')) return;
            if (!pathError) setPathDraft(null);
          }} />
        {pathError && <p role="alert" className="sftp-path-error" data-sftp-path-error>
          <span className="min-w-0 break-words">{pathError.message}</span>
          {pathError.permission && <button type="button" className="sftp-path-sudo" onClick={() => {
            void requestSudo().then(ok => { if (ok) void goToPath(); });
          }}>使用 sudo</button>}
        </p>}
      </div> : <nav className="sftp-crumbs" aria-label="当前路径" onDoubleClick={event => { if (event.target === event.currentTarget) startPathEdit(); }}>
        {ready && breadcrumbs(path).map((crumb, index, all) => <span key={crumb.path} className="flex min-w-0 items-center">
          {index > 1 && <ChevronRight className="sftp-crumb-separator" aria-hidden="true" />}
          <button type="button" className="sftp-crumb" aria-current={index === all.length - 1 ? 'location' : undefined}
            title={crumb.path} onClick={() => void load(crumb.path)}>{crumb.name}</button>
        </span>)}
        {ready && <ActionTooltip label="输入路径前往 (⌘L)"><button type="button" className="sftp-path-go" aria-label="输入路径前往" aria-keyshortcuts="Meta+L"
          onClick={startPathEdit} data-sftp-path-edit><TextCursorInput aria-hidden="true" /></button></ActionTooltip>}
      </nav>}
      {sudo && <span className="sftp-sudo-badge" title="sudo 模式：正在以 root 身份操作这台主机" data-sftp-sudo-badge><ShieldAlert aria-hidden="true" />sudo</span>}
      <label className="sftp-hidden-toggle"><span>隐藏文件</span>
        <Switch checked={showHidden} onCheckedChange={setShowHidden} aria-label="显示隐藏文件" data-sftp-hidden-toggle /></label>
      {actionButton('刷新', <RefreshCw className={cn(loading && 'motion-safe:animate-spin')} />, () => { if (phase === 'ready' && listing) void load(path); else void connect(); }, phase === 'connecting', { 'data-sftp-refresh': '' })}
      <ActionTooltip label={sudo ? '关闭 sudo 模式' : 'sudo 模式：以 root 身份访问需要管理员权限的文件'}>
        <Button variant="outline" size="icon-sm" aria-label={sudo ? '关闭 sudo 模式' : '开启 sudo 模式'} aria-pressed={sudo} disabled={!ready && !sudo}
          className="sftp-sudo-toggle" onClick={toggleSudo} data-sftp-sudo-toggle data-active={sudo || undefined}><ShieldAlert /></Button>
      </ActionTooltip>
      {actionButton('新建文件夹', <FolderPlus />, () => setEdit({ kind: 'mkdir' }), !ready, { 'data-sftp-mkdir': '' })}
      <Button size="sm" className="gap-1.5 pr-2" disabled={!ready} aria-haspopup="menu" aria-expanded={!!uploadMenu}
        onClick={event => { const button = event.currentTarget; setUploadMenu(previous => previous ? null : button); }} data-sftp-upload>
        <Upload />上传<ChevronDown className="size-3.5 opacity-70" aria-hidden="true" /></Button>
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
                <button type="button" title={entry.kind === 'dir' ? '下载文件夹' : '下载'} aria-label={`下载 ${entry.name}`} data-sftp-download-entry
                  onClick={event => { event.stopPropagation(); void download(entry); }}><Download /></button>
                <button type="button" title="重命名" aria-label={`重命名 ${entry.name}`} onClick={event => { event.stopPropagation(); setEdit({ kind: 'rename', entry }); }}><Pencil /></button>
                <button type="button" title="删除" aria-label={`删除 ${entry.name}`} onClick={event => { event.stopPropagation(); setEdit({ kind: 'delete', entry }); }}><Trash2 /></button>
              </span>
            </div>;
          })}
          {!entries.length && <p className="sftp-empty">{listing.entries.length ? '只有隐藏文件，打开「隐藏文件」开关可查看' : '此文件夹为空，可拖入文件或文件夹上传'}</p>}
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
        {transfers.length > running && <button type="button" className="sftp-clear" onClick={() => setTransfers(previous => previous.filter(isActive))}>清除已完成</button>}
      </header>
      {transfers.map(item => {
        const tree = !!item.files || item.state === 'preparing';
        const percent = item.state === 'preparing' ? null : transferPercent(item.done, item.total);
        const status = item.state === 'preparing' ? treeProgressText(item.files, 0, null, true)
          : item.state === 'running' ? tree ? treeProgressText(item.files, item.done, item.total)
            : `${formatSize(item.done)}${item.total != null ? ` / ${formatSize(item.total)}` : ''}`
          : item.summary ? treeResultText(item.summary)
          : item.state === 'done' ? '完成' : item.state === 'cancelled' ? '已取消' : '失败';
        const counts = item.summary ? summaryCounts(item.summary) : null;
        const details = !!counts && (item.summary?.cancelled || counts.failed + counts.skipped + counts.chosen > 0);
        return <div key={item.id} className="sftp-transfer" data-state={item.state} data-sftp-transfer={item.direction} data-sftp-tree={tree || undefined}>
          {item.direction === 'up' ? <ArrowUp aria-label="上传" /> : <ArrowDown aria-label="下载" />}
          <span className="min-w-0 flex-1">
            <span className="flex items-baseline gap-2"><span className="truncate" title={item.name}>{item.name}</span>
              <small className="ml-auto shrink-0 tabular-nums" data-sftp-transfer-status>{status}</small></span>
            {isActive(item) ? <>
              <span className="sftp-progress" role="progressbar" aria-valuemin={0} aria-valuemax={100} aria-valuenow={percent ?? undefined}
                data-indeterminate={percent == null || undefined}><span style={{ width: `${percent ?? 0}%` }} /></span>
              {tree && item.current && <small className="sftp-transfer-current" title={item.current}>{item.scanning ? `正在查看 ${item.current}` : item.current}</small>}
            </> : item.state === 'error' && <small className="block truncate text-destructive" title={item.error}>{item.error}</small>}
          </span>
          {details && <button type="button" className="sftp-details" onClick={() => setSummaryOf(item.id)} data-sftp-details>详情</button>}
          {isActive(item) && <button type="button" className="sftp-cancel" aria-label={`取消 ${item.name}`}
            onClick={() => { void invoke('sftp_cancel', { transferId: item.id }); }}><X /></button>}
        </div>;
      })}
    </section>}

    <MotionPresence>{menu && <SidebarMenu x={menu.x} y={menu.y} label={`${menu.entry.name} 操作`} onClose={() => setMenu(null)} items={[
      ...(menu.entry.kind === 'dir' ? [
        { label: '打开', icon: <Folder />, onSelect: () => void load(menu.entry.path) },
        { label: '下载…', icon: <Download />, onSelect: () => void download(menu.entry) },
      ] : [
        ...(editable(menu.entry) ? [{ label: '编辑', icon: <FilePen />, onSelect: () => onOpenFile?.(menu.entry) }] : []),
        { label: '下载…', icon: <Download />, onSelect: () => void download(menu.entry) },
      ]),
      { label: '重命名…', icon: <Pencil />, onSelect: () => setEdit({ kind: 'rename', entry: menu.entry }) },
      { label: '复制路径', icon: <Link2 />, onSelect: () => { void navigator.clipboard.writeText(menu.entry.path).then(() => toast.success('已复制路径'), () => toast.error('复制失败')); } },
      { label: '删除…', icon: <Trash2 />, destructive: true, separatorBefore: true, onSelect: () => setEdit({ kind: 'delete', entry: menu.entry }) },
    ]} />}</MotionPresence>
    <MotionPresence>{prompt?.kind === 'hostKeyChanged' && <HostKeyChangedDialog prompt={prompt}
      onCancel={() => { setPrompt(null); setPhase('error'); setMessage('主机指纹与记录不一致，已取消连接'); }}
      onTrust={() => { void connect({ replaceFingerprint: prompt.fingerprint }); }} />}</MotionPresence>
    <MotionPresence>{prompt && prompt.kind !== 'hostKeyChanged' && <PromptDialog host={host} prompt={prompt} onCancel={() => { setPrompt(null); setPhase('error'); setMessage('已取消连接'); }}
      onSubmit={value => {
        if (prompt.kind === 'hostKey') void connect({ trustFingerprint: value });
        else if (prompt.kind === 'password') void connect({ password: value });
        else void connect({ passphrase: value });
      }} />}</MotionPresence>
    <MotionPresence>{edit && <EditDialog edit={edit} onClose={() => setEdit(null)} onConfirm={async value => {
      const dir = path;
      try {
        if (edit.kind === 'mkdir') await write('新建文件夹', [joinRemote(dir, value)], asRoot => invoke('sftp_mkdir', { hostId, dir, name: value, sudo: asRoot }), dir);
        else if (edit.kind === 'rename') {
          const target = joinRemote(parentPath(edit.entry.path) ?? '/', value);
          await write('重命名', [`${edit.entry.path} → ${target}`], asRoot => invoke('sftp_rename', { hostId, path: edit.entry.path, name: value, sudo: asRoot }), dir);
        } else await write('删除', [edit.entry.path], asRoot => invoke('sftp_remove', { hostId, path: edit.entry.path, sudo: asRoot }), dir);
      } catch (error) {
        if (isDisconnectedError(error)) { setEdit(null); fail(error); return; }
        throw error;
      }
    }} />}</MotionPresence>
    <MotionPresence>{sudoAsk && <SudoDialog key={sudoAsk.stage} host={host} ask={sudoAsk} onCancel={() => finishSudo(false)}
      onConfirm={() => beginSudo()} onPassword={(password, remember) => beginSudo(password, remember)} />}</MotionPresence>
    <MotionPresence>{writeAsk && <WriteConfirmDialog ask={writeAsk} onClose={ok => { setWriteAsk(null); writeAsk.resolve(ok); }} />}</MotionPresence>
    <MotionPresence>{uploadMenu && <SidebarMenu x={0} y={0} anchor={uploadMenu} label="上传" onClose={() => setUploadMenu(null)} items={[
      { label: '上传文件…', icon: <FileUp />, onSelect: () => void chooseUpload(false) },
      { label: '上传文件夹…', icon: <FolderUp />, onSelect: () => void chooseUpload(true) },
    ]} />}</MotionPresence>
    <MotionPresence>{conflictAsk && <ConflictDialog ask={conflictAsk} onClose={answer => { setConflictAsk(null); conflictAsk.resolve(answer); }} />}</MotionPresence>
    <MotionPresence>{summaryTransfer?.summary && <SummaryDialog transfer={summaryTransfer} summary={summaryTransfer.summary}
      sudoRetry={!sudo && !!summaryTransfer.retry && hasPermissionFailure(summaryTransfer.summary)}
      onSudo={() => {
        const again = summaryTransfer.retry;
        setSummaryOf(null);
        void requestSudo().then(ok => { if (ok) again?.(); });
      }}
      onClose={() => setSummaryOf(null)} />}</MotionPresence>
  </div>;
}
