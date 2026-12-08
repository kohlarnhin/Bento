import { useCallback, useEffect, useImperativeHandle, useRef, useState, useSyncExternalStore, type RefObject } from 'react';
import { Pencil, Plus, RotateCcw, Unplug, X } from 'lucide-react';
import { invoke } from '@tauri-apps/api/core';
import { toast } from 'sonner';
import type { HostKeyIssue, SshHost } from '../types';
import { issueKey } from '../lib/hostKey';
import { HostKeyBanner, TrustConfirmDialog } from './HostKeyNotice';
import { closeTerminal, getTerminal, getTerminalSnapshot, restartTerminal, terminalKey, type TerminalStatus } from '../lib/terminalRegistry';
import { hostTarget, remoteTerminalId } from '../lib/remoteHosts';
import { terminalDisplayNumber } from '../lib/terminalUsability';
import { ProjectTerminal } from './ProjectTerminal';
import { RemoteFiles } from './RemoteFiles';
import { activeEditor, getEditorsSnapshot, requestCloseDoc, subscribeEditors } from '../lib/remoteEditors';
import Button from './ui/button';
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from './ui/dialog';
import { SegmentedControl } from './ui/segmented-control';
import { ActionTooltip } from './ui/tooltip';
import { MotionPresence } from './ui/motion-presence';
import { StatusDot } from './StatusDot';
import './remote.css';

export type RemoteView = 'files' | 'terminal';

export function RemoteHostView({ host, view, activeSlot, slots, terminals, maxTerminals, closeActiveTab, onSelectFiles, onSelectTerminal,
  onNewTerminal, onEdit }: {
  host: SshHost;
  view: RemoteView;
  activeSlot?: number;
  slots: number[];
  terminals: Record<string, TerminalStatus>;
  maxTerminals: number;
  closeActiveTab: RefObject<() => void>;
  onSelectFiles: () => void;
  onSelectTerminal: (slot: number) => void;
  onNewTerminal: () => Promise<void>;
  onEdit: () => void;
}) {
  const terminalId = remoteTerminalId(host.id);
  const terminalProject = { id: terminalId, name: host.name };
  const [creating, setCreating] = useState(false);
  const [closing, setClosing] = useState<{ slot: number; sessionId: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [filesOpened, setFilesOpened] = useState(view === 'files');
  useEffect(() => { if (view === 'files') setFilesOpened(true); }, [view]);
  const slot = view === 'terminal' && activeSlot !== undefined && slots.includes(activeSlot) ? activeSlot : undefined;
  const status = slot !== undefined ? terminals[terminalKey(terminalId, slot)] : undefined;
  const atLimit = slots.length >= maxTerminals;
  const connectedCount = slots.filter(item => terminals[terminalKey(terminalId, item)]?.alive).length;
  const editors = useSyncExternalStore(subscribeEditors, getEditorsSnapshot);
  const unsavedFiles = editors.docs.filter(doc => doc.hostId === host.id && doc.dirty).length;
  // The remote view shows no size footer; ProjectTerminal still reports both.
  const ignore = useCallback(() => {}, []);

  const create = () => {
    if (creating || atLimit) return;
    setCreating(true);
    void onNewTerminal().finally(() => setCreating(false));
  };
  const close = async (target: number, sessionId: string) => {
    setBusy(true);
    try { await closeTerminal(terminalId, target, sessionId); setClosing(null); }
    catch (error) { toast.error(`关闭终端失败：${error}`); }
    finally { setBusy(false); }
  };
  const requestClose = (target: number) => {
    const current = getTerminalSnapshot()[terminalKey(terminalId, target)];
    if (!current?.sessionId || current.opening) return;
    if (current.alive) setClosing({ slot: target, sessionId: current.sessionId });
    else void close(target, current.sessionId);
  };
  // A connection that failed on the host key shows what happened above the terminal.
  const endedKey = slot !== undefined && status?.sessionId && status.alive === false && !status.opening
    ? issueKey(host.id, slot, status.sessionId) : null;
  const [hostKey, setHostKey] = useState<{ key: string; issue: HostKeyIssue } | null>(null);
  const [dismissedKey, setDismissedKey] = useState<string | null>(null);
  const [confirmingTrust, setConfirmingTrust] = useState(false);
  const [trusting, setTrusting] = useState(false);
  useEffect(() => {
    if (!endedKey || slot === undefined || !status?.sessionId) return;
    let cancelled = false;
    invoke<HostKeyIssue | null>('remote_terminal_host_key', { hostId: host.id, slot, sessionId: status.sessionId })
      .then(found => { if (!cancelled && found) setHostKey({ key: endedKey, issue: found }); })
      .catch(error => console.warn('[host-key]', error));
    return () => { cancelled = true; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [endedKey]);
  const hostKeyIssue = hostKey && hostKey.key === endedKey && dismissedKey !== endedKey ? hostKey.issue : null;
  const trustHostKey = async () => {
    if (!hostKeyIssue?.fingerprint || slot === undefined || !status?.sessionId) return;
    setTrusting(true);
    try {
      await invoke('remote_terminal_trust_host_key', { hostId: host.id, fingerprint: hostKeyIssue.fingerprint, keyType: hostKeyIssue.keyType });
      try {
        await restartTerminal(terminalId, slot, status.sessionId);
      } catch (error) {
        await invoke('remote_terminal_trust_cancel', { hostId: host.id }).catch(() => {});
        throw error;
      }
      setConfirmingTrust(false);
      requestAnimationFrame(() => getTerminal(terminalId, slot)?.focus());
    } catch (error) {
      toast.error(`信任指纹失败：${error}`);
    } finally {
      setTrusting(false);
    }
  };

  const reconnect = async () => {
    if (slot === undefined || !status?.sessionId) return;
    try {
      await restartTerminal(terminalId, slot, status.sessionId);
      requestAnimationFrame(() => getTerminal(terminalId, slot)?.focus());
    } catch (error) { toast.error(`重新连接失败：${error}`); }
  };
  const latest = useRef({ view, slot, requestClose });
  latest.current = { view, slot, requestClose };
  const focusWhenReady = useCallback((ready: number) => {
    if (latest.current.view === 'terminal' && latest.current.slot === ready) getTerminal(terminalId, ready)?.focus();
  }, [terminalId]);
  useEffect(() => {
    if (view !== 'terminal' || slot === undefined) return;
    const frame = requestAnimationFrame(() => getTerminal(terminalId, slot)?.focus());
    return () => cancelAnimationFrame(frame);
  }, [view, slot, terminalId]);
  useImperativeHandle(closeActiveTab, () => () => {
    const { view: current, slot: target, requestClose: request } = latest.current;
    if (current === 'terminal' && target !== undefined) request(target);
    else if (current === 'files') {
      const editor = activeEditor(host.id);
      if (editor) requestCloseDoc(editor);
    }
  });

  const createLabel = atLimit ? `已达上限（${maxTerminals} 个），可在设置中调整` : '新建 SSH 连接 (⌘T)';
  const tabs = [
    { value: 'files', title: unsavedFiles ? `文件 · ${unsavedFiles} 个未保存` : undefined,
      label: <span className="workspace-tab-label" data-tab-label="文件"><span>文件</span>
        {unsavedFiles > 0 && <span className="h1-status-dot terminal-tab-attention" data-tone="stopped" data-files-unsaved
          aria-label={`${unsavedFiles} 个文件未保存`} />}</span> },
    ...(slots.length === 0 ? [{ value: 'new-terminal', label: <span className="workspace-tab-label" data-tab-label="终端"><span>终端</span></span> }] : []),
    ...slots.map(item => {
      const itemStatus = terminals[terminalKey(terminalId, item)];
      const name = `终端 ${terminalDisplayNumber(slots, item)}`;
      return {
        value: `terminal:${item}`,
        title: itemStatus?.alive === false ? `${name} · 已断开` : itemStatus?.title || name,
        label: <span className="workspace-tab-label" data-tab-label={name}><span>{name}</span>
          {itemStatus?.alive === false && <span className="h1-status-dot terminal-tab-attention" data-tone="error" aria-label="已断开" />}</span>,
        accessory: itemStatus?.sessionId ? <button type="button" className="terminal-tab-close" title={`关闭${name}`} aria-label={`关闭${name}`}
          disabled={busy || itemStatus.opening} onClick={() => requestClose(item)}><X size={10} aria-hidden="true" /></button> : undefined,
      };
    }),
  ];

  return <div className="h1-workspace remote-workspace" data-shown-view={view === 'files' ? 'overview' : 'terminal'} data-remote-host={host.id}>
    <header className="h1-toolbar" data-tauri-drag-region="deep">
      <div className="h1-toolbar-heading">
        <h1 className="dash-truncate" title={host.name}>{host.name}</h1>
        <span className="dash-badge" title={hostTarget(host)}>
          <StatusDot tone={connectedCount ? 'running' : 'stopped'} aria-hidden="true" />
          <span className="dash-truncate">{hostTarget(host)}</span>
        </span>
      </div>
      <div className="workspace-tab-controls">
        <SegmentedControl className="h1-workspace-tabs" label="远程主机视图" options={tabs}
          value={view === 'files' ? 'files' : slot !== undefined ? `terminal:${slot}` : 'files'} onChange={next => {
            if (next === 'files') onSelectFiles();
            else if (next === 'new-terminal') create();
            else onSelectTerminal(Number(next.slice('terminal:'.length)));
          }} />
        <ActionTooltip label={createLabel}>
          <span title={createLabel}>
            <button type="button" className="terminal-tab-add" aria-label={createLabel} aria-keyshortcuts="Meta+T" disabled={atLimit || creating}
              onClick={create} data-remote-new-terminal><Plus size={15} aria-hidden="true" /></button>
          </span>
        </ActionTooltip>
      </div>
      <div className="dash-actions">
        {status?.sessionId && (status.alive
          ? <button type="button" className="h1-button" onClick={() => requestClose(slot!)} data-remote-disconnect><Unplug size={13} aria-hidden="true" />断开</button>
          : <button type="button" className="h1-button" disabled={status.opening} onClick={() => { void reconnect(); }} data-remote-reconnect><RotateCcw size={13} aria-hidden="true" />重新连接</button>)}
        <button type="button" className="h1-button" onClick={onEdit} data-remote-edit><Pencil size={13} aria-hidden="true" />编辑</button>
      </div>
    </header>

    <div className="workspace-views">
      <div className="workspace-view" data-workspace-view="overview" {...{ inert: view !== 'files' ? '' : undefined }}>
        {filesOpened && <RemoteFiles host={host} active={view === 'files'} />}
      </div>
      <div className="workspace-view terminal-chrome" data-workspace-view="terminal" {...{ inert: view !== 'terminal' ? '' : undefined }}>
        {slot !== undefined && <div className="terminal-workspace remote-terminal" data-terminal-workspace="immersive">
          <div className="terminal-panes"><div className="terminal-pane-frame">
            <ProjectTerminal project={terminalProject} activeSlot={slot} terminalNumber={terminalDisplayNumber(slots, slot)!}
              interactive={view === 'terminal'} onReady={focusWhenReady} onFocus={ignore} onResize={ignore} />
          </div></div>
          {hostKeyIssue && <HostKeyBanner issue={hostKeyIssue} busy={trusting}
            onTrust={() => { if (hostKeyIssue.kind === 'changed') setConfirmingTrust(true); else void trustHostKey(); }}
            onDismiss={() => setDismissedKey(endedKey)} />}
          {status?.alive === false && !status.opening && !hostKeyIssue && <div className="remote-ended" role="status" data-remote-ended>
            <span>连接已结束{status.exitCode != null && status.exitCode !== 0 ? `（退出码 ${status.exitCode}）` : ''}</span>
            <Button size="sm" variant="terminal" onClick={() => { void reconnect(); }}>重新连接</Button>
            <Button size="sm" variant="terminal" onClick={() => requestClose(slot)}>关闭</Button>
          </div>}
        </div>}
        {slot === undefined && view === 'terminal' && <div className="remote-terminal-empty">
          <p>还没有打开 SSH 终端</p>
          <Button size="sm" variant="terminal" disabled={atLimit || creating} onClick={create}>连接 {hostTarget(host)}</Button>
        </div>}
      </div>
    </div>

    <MotionPresence>{confirmingTrust && hostKeyIssue && <TrustConfirmDialog issue={hostKeyIssue} busy={trusting}
      onConfirm={() => { void trustHostKey(); }} onCancel={() => setConfirmingTrust(false)} />}</MotionPresence>

    <MotionPresence>{closing && <Dialog open onOpenChange={open => { if (!open && !busy) setClosing(null); }}>
      <DialogContent hideClose={busy} data-remote-close-confirm>
        <DialogHeader>
          <DialogTitle>断开 {host.name}？</DialogTitle>
          <DialogDescription>这个终端中的 SSH 会话和正在运行的命令会结束，服务器上用 tmux / screen 保留的会话不受影响。</DialogDescription>
        </DialogHeader>
        <div className="flex justify-end gap-2">
          <Button variant="outline" disabled={busy} onClick={() => setClosing(null)}>取消</Button>
          <Button variant="destructive" disabled={busy} onClick={() => { void close(closing.slot, closing.sessionId); }}>断开</Button>
        </div>
      </DialogContent>
    </Dialog>}</MotionPresence>
  </div>;
}
