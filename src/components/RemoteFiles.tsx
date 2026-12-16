import { lazy, Suspense, useCallback, useEffect, useRef, useState, useSyncExternalStore } from 'react';
import { FileText, FolderOpen, Lock, X } from 'lucide-react';
import { toast } from 'sonner';
import type { SftpEntry, SshHost } from '../types';
import { isDisconnectedError, isPermissionError, isSudoExpired } from '../lib/remoteHosts';
import { suggestsDownload, tabLabels } from '../lib/remoteEditor';
import {
  cancelClose, closeDoc, getDoc, getEditorsSnapshot, openRemoteFile, reloadDoc, requestCloseDoc, saveDoc, setActiveEditor, setDocSudo, subscribeEditors,
  type RemoteTextFile,
} from '../lib/remoteEditors';
import type { RemoteEditorHandle } from './RemoteEditor';
import { SftpBrowser, type SftpControls, type SftpPhase } from './SftpBrowser';
import Button from './ui/button';
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from './ui/dialog';
import { MotionPresence } from './ui/motion-presence';

const RemoteEditor = lazy(() => import('./RemoteEditor').then(module => ({ default: module.RemoteEditor })));

type Pending =
  | { kind: 'conflict'; id: string; deleted: boolean; thenClose: boolean }
  | { kind: 'reload'; id: string };

/** The 文件 view of a host: the SFTP file list plus tabs for files opened in the editor. */
export function RemoteFiles({ host, active }: { host: SshHost; active: boolean }) {
  const snapshot = useSyncExternalStore(subscribeEditors, getEditorsSnapshot);
  const docs = snapshot.docs.filter(doc => doc.hostId === host.id);
  const activeId = snapshot.active[host.id] ?? null;
  const activeDoc = docs.find(doc => doc.id === activeId) ?? null;
  const closing = docs.find(doc => doc.id === snapshot.closing) ?? null;
  const labels = tabLabels(docs.map(doc => doc.path));
  const controls = useRef<SftpControls | null>(null);
  const editor = useRef<RemoteEditorHandle>(null);
  const [connection, setConnection] = useState<{ phase: SftpPhase; message: string }>({ phase: 'idle', message: '' });
  const [pending, setPending] = useState<Pending | null>(null);
  const [busy, setBusy] = useState(false);
  const mounted = useRef(true);
  useEffect(() => () => { mounted.current = false; }, []);
  // A tab closed elsewhere (or the host's docs dropped) must not leave a dialog behind.
  useEffect(() => { if (pending && !getDoc(pending.id)) setPending(null); });

  const onPhase = useCallback((phase: SftpPhase, message: string) => setConnection({ phase, message }), []);
  const offline = connection.phase === 'disconnected' || connection.phase === 'error'
    ? { message: connection.message || '连接已断开', onReconnect: () => controls.current?.reconnect(), busy: false }
    : connection.phase === 'connecting' || connection.phase === 'prompt'
      ? { message: '正在连接服务器', onReconnect: () => {}, busy: true } : undefined;

  const openFile = useCallback(async (entry: SftpEntry) => {
    const sudo = controls.current?.sudo() ?? false;
    const result = await openRemoteFile(host, entry.path, sudo);
    if (result.ok || !mounted.current) return;
    const error = result.error;
    if (isDisconnectedError(error)) { controls.current?.markDisconnected(String(error)); return; }
    if (!sudo && isPermissionError(error)) {
      toast.error('需要管理员权限', {
        description: `无法打开「${entry.name}」：${error}`,
        action: { label: '使用 sudo', onClick: () => { void controls.current?.requestSudo().then(ok => { if (ok) void openFile(entry); }); } },
      });
      return;
    }
    toast.error(`无法打开「${entry.name}」`, {
      description: String(error),
      action: suggestsDownload(error) ? { label: '下载', onClick: () => controls.current?.download(entry) } : undefined,
    });
  }, [host]);

  const save = useCallback(async (id: string, force = false, thenClose = false): Promise<void> => {
    const doc = getDoc(id);
    if (!doc || doc.saving) return;
    if (doc.readonly) { toast.error('这个文件是只读的，无法保存'); return; }
    // Every write as root is confirmed on its own.
    if (doc.sudo && !(await controls.current?.confirmWrite('保存', [doc.path]))) return;
    setBusy(true);
    try {
      const outcome = await saveDoc(id, force);
      if (outcome.status === 'conflict') { setPending({ kind: 'conflict', id, deleted: outcome.deleted, thenClose }); return; }
      setPending(null);
      if (thenClose) closeDoc(id);
    } catch (error) {
      if (isDisconnectedError(error)) controls.current?.markDisconnected(String(error));
      const retryAsRoot = (label: string) => ({ label, onClick: () => {
        void controls.current?.requestSudo().then(ok => { if (!ok || !getDoc(id)) return; setDocSudo(id, true); void save(id, force, thenClose); });
      } });
      if (doc.sudo && isSudoExpired(error)) toast.error(`保存「${doc.name}」失败`, { description: String(error), action: retryAsRoot('重新开启 sudo') });
      else if (!doc.sudo && isPermissionError(error)) toast.error('需要管理员权限', { description: `保存「${doc.name}」失败：${error}`, action: retryAsRoot('使用 sudo 保存') });
      else toast.error(`保存「${doc.name}」失败`, { description: String(error) });
    } finally {
      if (mounted.current) setBusy(false);
    }
  }, []);

  /** Reads the file again into its tab; returns what was read, or null when it failed. */
  const reload = useCallback(async (id: string): Promise<RemoteTextFile | null> => {
    const doc = getDoc(id);
    if (!doc) return null;
    setBusy(true);
    try {
      const file = await reloadDoc(id);
      if (getEditorsSnapshot().active[doc.hostId] !== id) setActiveEditor(doc.hostId, id);
      // The editor is mounted for the active tab; let it apply the text after this render.
      requestAnimationFrame(() => {
        if (editor.current?.docId !== id) return;
        editor.current.replaceText(file);
        toast.success(`已重新载入「${doc.name}」`, { description: '按 ⌘Z 可以找回刚才的修改' });
      });
      setPending(null);
      return file;
    } catch (error) {
      if (isDisconnectedError(error)) controls.current?.markDisconnected(String(error));
      toast.error(`重新载入「${doc.name}」失败`, { description: String(error) });
      return null;
    } finally {
      if (mounted.current) setBusy(false);
    }
  }, []);

  /** A read-only file: turn on sudo mode and reopen it as root. */
  const editAsRoot = async (id: string) => {
    if (!(await controls.current?.requestSudo()) || !getDoc(id)) return;
    setDocSudo(id, true);
    // Judge by the file just read: the tab's own readonly flag is only updated on the next frame,
    // so checking it here saw the old 只读 and silently switched the tab back to saving without sudo.
    const file = await reload(id);
    if (!file || file.readonly) setDocSudo(id, false);
  };

  const requestClose = (id: string) => {
    const doc = getDoc(id);
    // Show the file whose changes the question is about.
    if (doc?.dirty) setActiveEditor(host.id, id);
    requestCloseDoc(id);
  };

  return <div className="remote-files" data-remote-files={host.id}>
    {docs.length > 0 && <div className="remote-file-tabs" role="tablist" aria-label="已打开的文件" data-workspace-content>
      <button type="button" role="tab" aria-selected={activeId === null} className="remote-file-tab" data-file-tab="list"
        onClick={() => setActiveEditor(host.id, null)}><FolderOpen aria-hidden="true" /><span>文件列表</span></button>
      {docs.map((doc, index) => <div key={doc.id} className="remote-file-tab" role="presentation" data-selected={doc.id === activeId || undefined}
        data-file-tab={doc.path} data-dirty={doc.dirty || undefined}>
        <button type="button" role="tab" aria-selected={doc.id === activeId} title={`${doc.path}${doc.dirty ? '（未保存）' : ''}`}
          onClick={() => setActiveEditor(host.id, doc.id)}
          onAuxClick={event => { if (event.button === 1) { event.preventDefault(); requestClose(doc.id); } }}>
          {doc.readonly ? <Lock aria-hidden="true" /> : <FileText aria-hidden="true" />}<span className="truncate">{labels[index]}</span>
        </button>
        <button type="button" className="remote-file-tab-close" aria-label={`关闭 ${doc.name}${doc.dirty ? '（未保存）' : ''}`}
          title={doc.dirty ? '未保存 · 关闭' : '关闭'} disabled={doc.saving} onClick={() => requestClose(doc.id)}>
          {doc.dirty && <span className="remote-file-dirty" aria-hidden="true" />}<X aria-hidden="true" />
        </button>
      </div>)}
    </div>}
    <div className="remote-files-pane" hidden={activeDoc !== null}>
      <SftpBrowser key={[host.id, host.address, host.port, host.username, host.auth, host.keyPath ?? ''].join('\n')}
        host={host} active={active && activeDoc === null} onOpenFile={entry => { void openFile(entry); }} controls={controls} onPhase={onPhase} />
    </div>
    {activeDoc && <Suspense fallback={<div className="remote-editor" aria-busy="true" />}><RemoteEditor key={activeDoc.id} ref={editor} doc={activeDoc} active={active}
      offline={activeDoc.phase === 'ready' ? offline : undefined}
      onSave={() => { void save(activeDoc.id); }}
      onReload={() => { if (activeDoc.dirty) setPending({ kind: 'reload', id: activeDoc.id }); else void reload(activeDoc.id); }}
      onSudo={activeDoc.sudo ? undefined : () => { void editAsRoot(activeDoc.id); }} /></Suspense>}

    <MotionPresence>{closing && !pending && <Dialog open onOpenChange={open => { if (!open && !busy) cancelClose(); }}>
      <DialogContent className="max-w-sm" hideClose={busy} data-editor-close-confirm>
        <DialogHeader>
          <DialogTitle className="break-all">保存对「{closing.name}」的修改吗？</DialogTitle>
          <DialogDescription className="break-all">不保存的话，这些修改会丢失。</DialogDescription>
        </DialogHeader>
        <div className="flex justify-end gap-2">
          <Button variant="outline" disabled={busy} onClick={cancelClose}>取消</Button>
          <Button variant="outline" disabled={busy} onClick={() => closeDoc(closing.id)} data-editor-discard>不保存</Button>
          <Button disabled={busy || closing.readonly || !!offline} onClick={() => { const id = closing.id; cancelClose(); void save(id, false, true); }}>
            {busy ? '保存中…' : '保存'}</Button>
        </div>
      </DialogContent>
    </Dialog>}</MotionPresence>

    <MotionPresence>{pending && getDoc(pending.id) && <Dialog open onOpenChange={open => { if (!open && !busy) setPending(null); }}>
      <DialogContent className="max-w-md" hideClose={busy} data-editor-conflict={pending.kind === 'conflict' ? (pending.deleted ? 'deleted' : 'changed') : undefined}
        data-editor-reload-confirm={pending.kind === 'reload' || undefined}>
        {pending.kind === 'conflict' ? <>
          <DialogHeader>
            <DialogTitle className="break-all">{pending.deleted ? `「${getDoc(pending.id)!.name}」已在服务器上被删除` : `「${getDoc(pending.id)!.name}」已在服务器上被修改`}</DialogTitle>
            <DialogDescription className="break-all">{pending.deleted
              ? '打开之后，这个文件被删除或改名了。可以用编辑器中的内容重新创建它。'
              : '打开之后，有人（或某个程序）改动了这个文件。覆盖会用你的版本替换服务器上的内容；重新载入会换成服务器上的版本，你的修改可以用 ⌘Z 找回。'}</DialogDescription>
          </DialogHeader>
          <div className="flex justify-end gap-2">
            <Button variant="outline" disabled={busy} onClick={() => setPending(null)}>取消</Button>
            {!pending.deleted && <Button variant="outline" disabled={busy} onClick={() => { void reload(pending.id); }} data-editor-conflict-reload>重新载入</Button>}
            <Button variant="destructive" disabled={busy} onClick={() => { void save(pending.id, true, pending.thenClose); }} data-editor-conflict-overwrite>
              {busy ? '保存中…' : pending.deleted ? '重新创建' : '覆盖'}</Button>
          </div>
        </> : <>
          <DialogHeader>
            <DialogTitle className="break-all">放弃修改并重新载入「{getDoc(pending.id)!.name}」？</DialogTitle>
            <DialogDescription>编辑器会换成服务器上的内容，你的修改可以用 ⌘Z 找回。</DialogDescription>
          </DialogHeader>
          <div className="flex justify-end gap-2">
            <Button variant="outline" disabled={busy} onClick={() => setPending(null)}>取消</Button>
            <Button disabled={busy} onClick={() => { void reload(pending.id); }}>重新载入</Button>
          </div>
        </>}
      </DialogContent>
    </Dialog>}</MotionPresence>
  </div>;
}
