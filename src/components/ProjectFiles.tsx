import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { ChevronRight, CloudUpload, Copy, Eye, EyeOff, File, Folder, FolderOpen, Link2, RefreshCw, Server, Settings2 } from 'lucide-react';
import { toast } from 'sonner';
import type { SftpConnectResponse, SftpPrompt, SftpTransferProgress, SftpTreePlan, SftpTreeSummary, SshHost } from '../types';
import { formatModified, formatSize, hostTarget, joinRemote, summaryCounts, treeProgressText } from '../lib/remoteHosts';
import { cn } from '../lib/utils';
import { PromptDialog, SudoDialog } from './SftpBrowser';
import { SidebarMenu } from './SidebarMenu';
import Button from './ui/button';
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from './ui/dialog';
import { Input } from './ui/input';
import { Select } from './ui/select';
import { Switch } from './ui/switch';
import { ActionTooltip } from './ui/tooltip';
import { MotionPresence } from './ui/motion-presence';

export interface LocalEntry { name: string; rel: string; path: string; dir: boolean; link: boolean; size: number | null; modified: number | null }
/** Where a project uploads to: one server folder, plus the last root/overwrite choices. */
export interface ProjectDeploy { hostId: string; remoteDir: string; sudo: boolean; overwrite: boolean }

type SudoBegin = { status: 'ready' } | { status: 'password'; message: string | null };
const HIDDEN_KEY = 'bento.projectFiles.showHidden';

/** The project's saved upload target and the hosts it can point at. */
export function useProjectDeploy(projectId: string) {
  const [deploy, setDeploy] = useState<ProjectDeploy | null>(null);
  const [hosts, setHosts] = useState<SshHost[]>([]);
  const [editing, setEditing] = useState<{ resolve: (deploy: ProjectDeploy | null) => void } | null>(null);
  const loadHosts = useCallback(() => invoke<SshHost[]>('remote_hosts_list').then(setHosts, () => setHosts([])), []);
  useEffect(() => {
    let current = true;
    setDeploy(null);
    void invoke<ProjectDeploy | null>('project_deploy_get', { projectId }).then(saved => { if (current) setDeploy(saved); }, () => undefined);
    void loadHosts();
    return () => { current = false; };
  }, [projectId, loadHosts]);
  const save = useCallback(async (next: ProjectDeploy | null) => {
    await invoke('project_deploy_set', { projectId, deploy: next });
    setDeploy(next);
  }, [projectId]);
  /** Opens the target dialog; resolves with the saved target, or null when cancelled. */
  const configure = useCallback(() => {
    void loadHosts();
    editing?.resolve(null);
    return new Promise<ProjectDeploy | null>(resolve => setEditing({ resolve }));
  }, [editing, loadHosts]);
  const host = deploy ? hosts.find(item => item.id === deploy.hostId) ?? null : null;
  const dialog = <MotionPresence>{editing && <DeployDialog hosts={hosts} initial={deploy}
    onCancel={() => { editing.resolve(null); setEditing(null); }}
    onClear={deploy ? async () => { await save(null); editing.resolve(null); setEditing(null); toast.success('已清除上传目标'); } : undefined}
    onSave={async next => { await save(next); editing.resolve(next); setEditing(null); toast.success('已保存上传目标'); }} />}</MotionPresence>;
  return { deploy, host, hosts, save, configure, dialog };
}
export type ProjectDeployState = ReturnType<typeof useProjectDeploy>;

export function deployLabel(deploy: ProjectDeploy | null, host: SshHost | null): string {
  if (!deploy) return '未配置';
  return `${host ? host.name || host.address : '已删除的主机'} · ${deploy.remoteDir}`;
}

function DeployDialog({ hosts, initial, onSave, onCancel, onClear }: {
  hosts: SshHost[]; initial: ProjectDeploy | null; onSave: (deploy: ProjectDeploy) => Promise<void>; onCancel: () => void; onClear?: () => Promise<void>;
}) {
  const [hostId, setHostId] = useState(initial?.hostId ?? hosts[0]?.id ?? '');
  const [remoteDir, setRemoteDir] = useState(initial?.remoteDir ?? '');
  const [sudo, setSudo] = useState(initial?.sudo ?? false);
  const [overwrite, setOverwrite] = useState(initial?.overwrite ?? true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  useEffect(() => { if (!hostId && hosts[0]) setHostId(hosts[0].id); }, [hosts, hostId]);
  const dir = remoteDir.trim().replace(/(.)\/+$/u, '$1');
  const valid = !!hostId && hosts.some(host => host.id === hostId) && !!dir;
  const run = (work: Promise<void>) => { setBusy(true); setError(''); void work.catch(reason => setError(String(reason))).finally(() => setBusy(false)); };
  return <Dialog open onOpenChange={open => { if (!open && !busy) onCancel(); }}>
    <DialogContent className="max-w-md" hideClose={busy} data-project-deploy-dialog>
      <DialogHeader>
        <DialogTitle>上传目标</DialogTitle>
        <DialogDescription>项目里的文件会上传到这台服务器的这个目录下，并保持相同的相对路径。</DialogDescription>
      </DialogHeader>
      {hosts.length === 0 ? <p className="text-sm text-muted-foreground">还没有服务器。请先在侧边栏「主机」中添加一台。</p> :
        <form className="space-y-4" onSubmit={event => {
          event.preventDefault();
          if (valid && !busy) run(onSave({ hostId, remoteDir: dir, sudo, overwrite }));
        }}>
          <div className="space-y-1.5">
            <label className="text-[12.5px] text-muted-foreground" htmlFor="project-deploy-host">服务器</label>
            <Select id="project-deploy-host" label="服务器" value={hostId} disabled={busy}
              options={hosts.map(host => ({ value: host.id, label: `${host.name || host.address}（${hostTarget(host)}）` }))} onValueChange={setHostId} />
          </div>
          <div className="space-y-1.5">
            <label className="text-[12.5px] text-muted-foreground" htmlFor="project-deploy-dir">目录</label>
            <Input id="project-deploy-dir" value={remoteDir} disabled={busy} spellCheck={false} autoComplete="off" placeholder="/srv/app 或 ~/app"
              onChange={event => setRemoteDir(event.target.value)} data-project-deploy-dir />
          </div>
          <label className="flex items-center justify-between gap-3 text-[13px]">
            <span>默认以 root 身份上传<small className="block text-[11.5px] text-muted-foreground">通过 sudo 写入需要管理员权限的目录</small></span>
            <Switch checked={sudo} disabled={busy} onCheckedChange={setSudo} aria-label="默认以 root 身份上传" />
          </label>
          <label className="flex items-center justify-between gap-3 text-[13px]">
            <span>默认覆盖已存在的文件<small className="block text-[11.5px] text-muted-foreground">关闭时同名文件会跳过</small></span>
            <Switch checked={overwrite} disabled={busy} onCheckedChange={setOverwrite} aria-label="默认覆盖已存在的文件" />
          </label>
          {error && <p role="alert" className="break-all text-xs text-destructive">{error}</p>}
          <div className="flex justify-between gap-2">
            <span>{onClear && <Button type="button" variant="ghost" disabled={busy} onClick={() => run(onClear())}>清除</Button>}</span>
            <span className="flex gap-2">
              <Button type="button" variant="outline" disabled={busy} onClick={onCancel}>取消</Button>
              <Button type="submit" disabled={!valid || busy}>{busy ? '保存中…' : '保存'}</Button>
            </span>
          </div>
        </form>}
    </DialogContent>
  </Dialog>;
}

type UploadChoice = { sudo: boolean; overwrite: boolean };
interface UploadAsk { entry: LocalEntry; remoteDir: string; host: SshHost; deploy: ProjectDeploy; resolve: (choice: UploadChoice | null | 'change') => void }

function UploadDialog({ ask, onClose, onChangeTarget }: { ask: UploadAsk; onClose: (choice: { sudo: boolean; overwrite: boolean } | null) => void; onChangeTarget: () => void }) {
  const [sudo, setSudo] = useState(ask.deploy.sudo);
  const [overwrite, setOverwrite] = useState(ask.deploy.overwrite);
  const target = joinRemote(ask.remoteDir, ask.entry.name);
  return <Dialog open onOpenChange={open => { if (!open) onClose(null); }}>
    <DialogContent className="max-w-md" data-project-upload-dialog>
      <DialogHeader>
        <DialogTitle className="break-all">上传「{ask.entry.name}」</DialogTitle>
        <DialogDescription className="break-all">到 {ask.host.name || ask.host.address}（{hostTarget(ask.host)}）的 <code>{target}</code>{ask.entry.dir ? '（文件夹及其中所有内容）' : ''}</DialogDescription>
      </DialogHeader>
      <form className="space-y-4" onSubmit={event => { event.preventDefault(); onClose({ sudo, overwrite }); }}>
        <label className="flex items-center justify-between gap-3 text-[13px]">
          <span>以 root 身份上传<small className="block text-[11.5px] text-muted-foreground">通过 sudo 写入，适合 /etc、/var/www 等目录</small></span>
          <Switch checked={sudo} onCheckedChange={setSudo} aria-label="以 root 身份上传" data-project-upload-sudo />
        </label>
        <label className="flex items-center justify-between gap-3 text-[13px]">
          <span>覆盖已存在的文件<small className="block text-[11.5px] text-muted-foreground">关闭时同名文件会跳过</small></span>
          <Switch checked={overwrite} onCheckedChange={setOverwrite} aria-label="覆盖已存在的文件" data-project-upload-overwrite />
        </label>
        <div className="flex justify-between gap-2">
          <Button type="button" variant="ghost" onClick={onChangeTarget}>更改目标…</Button>
          <span className="flex gap-2">
            <Button type="button" variant="outline" onClick={() => onClose(null)}>取消</Button>
            <Button type="submit" autoFocus>上传</Button>
          </span>
        </div>
      </form>
    </DialogContent>
  </Dialog>;
}

const remoteParent = (base: string, rel: string) => {
  const parent = rel.includes('/') ? rel.slice(0, rel.lastIndexOf('/')) : '';
  return parent ? joinRemote(base, parent) : base;
};

/** Uploads one project entry to the saved target: asks root/overwrite, connects, runs and reports. */
function useProjectUploader(target: ProjectDeployState) {
  const [ask, setAsk] = useState<UploadAsk | null>(null);
  const [prompt, setPrompt] = useState<{ host: SshHost; prompt: Exclude<SftpPrompt, { kind: 'hostKeyChanged' }>; resolve: (value: string | null) => void } | null>(null);
  const [sudoAsk, setSudoAsk] = useState<{ host: SshHost; message: string | null; resolve: (answer: { password: string; remember: boolean } | null) => void } | null>(null);
  const targetRef = useRef(target);
  targetRef.current = target;

  const connect = async (host: SshHost) => {
    let answer: Record<string, string> = {};
    for (;;) {
      const result = await invoke<SftpConnectResponse>('sftp_connect', { hostId: host.id, password: null, passphrase: null, trustFingerprint: null, replaceFingerprint: null, ...answer });
      if (!result.prompt) return result;
      const question = result.prompt;
      if (question.kind === 'hostKeyChanged') throw new Error('主机指纹与记录不一致，请先在该主机的文件页核对');
      const value = await new Promise<string | null>(resolve => setPrompt({ host, prompt: question, resolve }));
      setPrompt(null);
      if (value === null) return null;
      answer = question.kind === 'hostKey' ? { trustFingerprint: value } : question.kind === 'password' ? { password: value } : { passphrase: value };
    }
  };

  const beginSudo = async (host: SshHost) => {
    let password: string | null = null, remember = false;
    for (;;) {
      const result = await invoke<SudoBegin>('sftp_sudo_begin', { hostId: host.id, password, remember });
      if (result.status === 'ready') return true;
      const given = await new Promise<{ password: string; remember: boolean } | null>(resolve => setSudoAsk({ host, message: result.message, resolve }));
      setSudoAsk(null);
      if (!given) return false;
      ({ password, remember } = given);
    }
  };

  const transfer = async (host: SshHost, entry: LocalEntry, remoteDir: string, choice: { sudo: boolean; overwrite: boolean }) => {
    const id = crypto.randomUUID();
    const title = `正在上传「${entry.name}」`;
    const cancel = { label: '取消', onClick: () => { void invoke('sftp_cancel', { transferId: id }).catch(() => undefined); } };
    toast.loading(title, { id, description: '正在连接…', action: cancel, duration: Infinity });
    let startedSudo = false;
    const stop = await listen<SftpTransferProgress>('sftp-transfer', ({ payload }) => {
      if (payload.transferId !== id) return;
      toast.loading(title, { id, description: treeProgressText(payload.files, payload.done, payload.total, payload.scanning), action: cancel, duration: Infinity });
    });
    try {
      const connected = await connect(host);
      if (!connected) { toast.dismiss(id); return; }
      const home = connected.home ?? '';
      let dir = remoteDir.replace(/^~(?=\/|$)/u, home || '~');
      if (dir.startsWith('~')) dir = dir.replace(/^~\/?/u, '') || '.';
      if (choice.sudo && !connected.sudo) {
        toast.loading(title, { id, description: '正在开启 sudo…', action: cancel, duration: Infinity });
        if (!(await beginSudo(host))) { toast.dismiss(id); return; }
        startedSudo = true;
      }
      const sudo = choice.sudo || !!connected.sudo;
      const plan = await invoke<SftpTreePlan>('sftp_upload_prepare', { hostId: host.id, transferId: id, paths: [entry.path], remoteDir: dir, sudo, createDir: true });
      const overwrite = plan.conflicts.length && !choice.overwrite ? [] : null;
      const summary = await invoke<SftpTreeSummary>('sftp_tree_run', { hostId: host.id, transferId: id, overwrite });
      const counts = summaryCounts(summary);
      const where = `${host.name || host.address}:${joinRemote(dir, entry.name)}`;
      const opts = { id, action: undefined, duration: 6000 };
      if (summary.cancelled) toast.info(`已取消上传「${entry.name}」`, { ...opts, description: `完成 ${summary.files} / ${summary.filesTotal} 个文件，已完成的保留` });
      else if (counts.failed) toast.warning(`上传完成：${summary.files} 个成功，${counts.failed} 个失败`, { ...opts, description: summary.failed[0] ? `${summary.failed[0].path}：${summary.failed[0].reason}` : where });
      else if (!summary.files && counts.chosen) toast.info('没有上传文件', { ...opts, description: `已跳过 ${counts.chosen} 个同名文件` });
      else toast.success(`已上传「${entry.name}」`, { ...opts, description: [`${summary.files} 个文件`, counts.chosen ? `跳过 ${counts.chosen} 个同名文件` : '', where].filter(Boolean).join(' · ') });
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      if (message === '已取消') toast.info(`已取消上传「${entry.name}」`, { id, action: undefined, duration: 4000 });
      else toast.error(`上传「${entry.name}」失败`, { id, description: message, action: undefined, duration: 8000 });
    } finally {
      stop();
      if (startedSudo) void invoke('sftp_sudo_end', { hostId: host.id }).catch(() => undefined);
    }
  };

  /** Right-click → 上传到服务器: picks the target when none is saved, then asks root/overwrite. */
  const upload = async (entry: LocalEntry) => {
    let { deploy, host } = targetRef.current;
    if (!deploy || !host) {
      if (deploy && !host) toast.warning('上传目标的主机已不存在，请重新选择');
      deploy = await targetRef.current.configure();
      if (!deploy) return;
      host = targetRef.current.hosts.find(item => item.id === deploy!.hostId) ?? null;
      if (!host) return;
    }
    for (;;) {
      const current = deploy;
      const choice = await new Promise<UploadChoice | null | 'change'>(resolve =>
        setAsk({ entry, remoteDir: remoteParent(current.remoteDir, entry.rel), host: host!, deploy: current, resolve }));
      setAsk(null);
      if (choice === null) return;
      if (choice === 'change') {
        const next = await targetRef.current.configure();
        if (next) { deploy = next; host = targetRef.current.hosts.find(item => item.id === next.hostId) ?? host; }
        continue;
      }
      if (choice.sudo !== current.sudo || choice.overwrite !== current.overwrite) {
        void targetRef.current.save({ ...current, ...choice }).catch(error => toast.error(`保存上传选项失败：${error}`));
      }
      await transfer(host!, entry, remoteParent(current.remoteDir, entry.rel), choice);
      return;
    }
  };

  const dialogs = <>
    <MotionPresence>{ask && <UploadDialog ask={ask} onClose={choice => ask.resolve(choice)}
      onChangeTarget={() => ask.resolve('change')} />}</MotionPresence>
    <MotionPresence>{prompt && <PromptDialog host={prompt.host} prompt={prompt.prompt} onCancel={() => prompt.resolve(null)} onSubmit={value => prompt.resolve(value)} />}</MotionPresence>
    <MotionPresence>{sudoAsk && <SudoDialog host={sudoAsk.host} ask={{ stage: 'password', message: sudoAsk.message }} onCancel={() => sudoAsk.resolve(null)}
      onConfirm={async () => undefined} onPassword={async (password, remember) => sudoAsk.resolve({ password, remember })} />}</MotionPresence>
  </>;
  return { upload, dialogs };
}

/** The project's files as a tree; right-click a file or folder to upload it to the project's server folder. */
export function ProjectFiles({ projectId, active, target, onReveal }: {
  projectId: string; active: boolean; target: ProjectDeployState; onReveal: (path: string) => void;
}) {
  const [children, setChildren] = useState<Record<string, LocalEntry[]>>({});
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set());
  const [loading, setLoading] = useState<Set<string>>(() => new Set());
  const [error, setError] = useState('');
  const [selected, setSelected] = useState<string | null>(null);
  const [menu, setMenu] = useState<{ x: number; y: number; entry: LocalEntry } | null>(null);
  const [showHidden, setShowHidden] = useState(() => { try { return localStorage.getItem(HIDDEN_KEY) === 'true'; } catch { return false; } });
  const { upload, dialogs } = useProjectUploader(target);
  const started = useRef(false);

  useEffect(() => { try { localStorage.setItem(HIDDEN_KEY, String(showHidden)); } catch { /* In-memory fallback. */ } }, [showHidden]);

  const load = useCallback(async (rel: string) => {
    setLoading(previous => new Set(previous).add(rel));
    try {
      const entries = await invoke<LocalEntry[]>('project_files_list', { projectId, rel });
      setChildren(previous => ({ ...previous, [rel]: entries }));
      if (!rel) setError('');
    } catch (reason) {
      if (!rel) setError(String(reason)); else toast.error(String(reason));
    } finally {
      setLoading(previous => { const next = new Set(previous); next.delete(rel); return next; });
    }
  }, [projectId]);

  useEffect(() => { started.current = false; setChildren({}); setExpanded(new Set()); setSelected(null); }, [projectId]);
  useEffect(() => {
    if (!active || started.current) return;
    started.current = true;
    void load('');
  }, [active, load]);

  const refresh = () => { void load(''); expanded.forEach(rel => { void load(rel); }); };
  const toggle = (entry: LocalEntry) => {
    setExpanded(previous => {
      const next = new Set(previous);
      if (next.has(entry.rel)) next.delete(entry.rel);
      else { next.add(entry.rel); if (!children[entry.rel]) void load(entry.rel); }
      return next;
    });
  };

  const rows = useMemo(() => {
    const out: { entry: LocalEntry; depth: number }[] = [];
    const walk = (rel: string, depth: number) => {
      for (const entry of children[rel] ?? []) {
        if (!showHidden && entry.name.startsWith('.')) continue;
        out.push({ entry, depth });
        if (entry.dir && expanded.has(entry.rel)) walk(entry.rel, depth + 1);
      }
    };
    walk('', 0);
    return out;
  }, [children, expanded, showHidden]);

  const { deploy, host } = target;
  return <div className="project-files" data-project-files={projectId}>
    <div className="project-files-toolbar">
      <button type="button" className="project-files-target" onClick={() => { void target.configure(); }} title="设置上传目标" data-project-deploy-target>
        <Server className="size-3.5" aria-hidden="true" />
        <span className="text-muted-foreground">上传到</span>
        <span className={cn('truncate', !deploy && 'text-muted-foreground')}>{deployLabel(deploy, host)}</span>
        <Settings2 className="size-3.5 opacity-60" aria-hidden="true" />
      </button>
      <span className="flex-1" />
      <ActionTooltip label={showHidden ? '不显示隐藏文件' : '显示隐藏文件'}>
        <Button variant="outline" size="icon-sm" aria-label={showHidden ? '不显示隐藏文件' : '显示隐藏文件'} aria-pressed={showHidden}
          onClick={() => setShowHidden(value => !value)}>{showHidden ? <Eye /> : <EyeOff />}</Button>
      </ActionTooltip>
      <ActionTooltip label="刷新">
        <Button variant="outline" size="icon-sm" aria-label="刷新" onClick={refresh}><RefreshCw className={cn(loading.has('') && 'motion-safe:animate-spin')} /></Button>
      </ActionTooltip>
    </div>
    <div className="h1-group project-files-list" role="tree" aria-label="项目文件">
      {error ? <p className="project-files-empty" role="alert">{error}</p>
        : rows.length === 0 ? <p className="project-files-empty">{loading.has('') ? '正在读取…' : '此项目没有文件'}</p>
        : rows.map(({ entry, depth }) => {
          const open = entry.dir && expanded.has(entry.rel);
          const Icon = entry.dir ? (open ? FolderOpen : Folder) : entry.link ? Link2 : File;
          return <div key={entry.rel} role="treeitem" aria-level={depth + 1} aria-expanded={entry.dir ? open : undefined} tabIndex={0}
            className="project-files-row" data-selected={selected === entry.rel || undefined} data-project-file={entry.rel}
            style={{ paddingInlineStart: 8 + depth * 16 }}
            onClick={() => { setSelected(entry.rel); if (entry.dir) toggle(entry); }}
            onKeyDown={event => {
              if (event.key === 'Enter' && entry.dir) { event.preventDefault(); toggle(entry); }
              if (event.key === 'ContextMenu' || (event.key === 'F10' && event.shiftKey)) {
                event.preventDefault();
                const box = event.currentTarget.getBoundingClientRect();
                setSelected(entry.rel); setMenu({ x: box.left + 24, y: box.bottom, entry });
              }
            }}
            onContextMenu={event => { event.preventDefault(); setSelected(entry.rel); setMenu({ x: event.clientX, y: event.clientY, entry }); }}>
            <ChevronRight className={cn('project-files-chevron', !entry.dir && 'invisible', open && 'rotate-90')} aria-hidden="true" />
            <Icon className="project-files-icon" data-kind={entry.dir ? 'dir' : 'file'} aria-hidden="true" />
            <span className="truncate" title={entry.rel}>{entry.name}</span>
            <span className="project-files-meta">{entry.dir ? '' : formatSize(entry.size)}</span>
            <span className="project-files-meta project-files-time">{formatModified(entry.modified)}</span>
          </div>;
        })}
    </div>
    <MotionPresence>{menu && <SidebarMenu x={menu.x} y={menu.y} label={`${menu.entry.name} 操作`} onClose={() => setMenu(null)} items={[
      { label: '上传到服务器…', icon: <CloudUpload />, onSelect: () => { void upload(menu.entry); } },
      { label: '复制路径', icon: <Copy />, onSelect: () => { void navigator.clipboard.writeText(menu.entry.path).then(() => toast.success('已复制路径'), () => toast.error('复制失败')); } },
      { label: '在 Finder 中显示', icon: <Folder />, onSelect: () => onReveal(menu.entry.path) },
      { label: '上传目标…', icon: <Settings2 />, separatorBefore: true, onSelect: () => { void target.configure(); } },
    ]} />}</MotionPresence>
    {dialogs}
  </div>;
}
