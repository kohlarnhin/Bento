import { forwardRef, useEffect, useImperativeHandle, useRef, useState } from 'react';
import { EditorView } from '@codemirror/view';
import { openSearchPanel } from '@codemirror/search';
import { Lock, RefreshCw, Save, Search, ShieldAlert, TriangleAlert } from 'lucide-react';
import { cursorLabel, encodingLabel, eolLabel, languageLabels } from '../lib/remoteEditor';
import { getLive, markLanguageLoaded, markReloaded, rememberScroll, updateLiveState, type RemoteDoc, type RemoteTextFile } from '../lib/remoteEditors';
import { loadLanguage, readOnlyExtension, SAVE_EVENT } from '../lib/remoteEditorSetup';
import Button from './ui/button';
import { ActionTooltip } from './ui/tooltip';

export interface RemoteEditorHandle {
  docId: string;
  /** Replaces the text with a fresh copy from the server; ⌘Z still brings the edits back. */
  replaceText: (file: RemoteTextFile) => void;
  focus: () => void;
}

interface Props {
  doc: RemoteDoc;
  active: boolean;
  /** Why saving is impossible right now (a lost connection), with a way to fix it. */
  offline?: { message: string; onReconnect: () => void; busy: boolean };
  onSave: () => void;
  onReload: () => void;
  /** Reopens a read-only file as root (asks to turn on sudo mode first). */
  onSudo?: () => void;
}

export const RemoteEditor = forwardRef<RemoteEditorHandle, Props>(function RemoteEditor({ doc, active, offline, onSave, onReload, onSudo }, ref) {
  const container = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView | null>(null);
  const [cursor, setCursor] = useState({ line: 1, column: 1, selected: 0 });
  const latest = useRef({ onSave });
  latest.current = { onSave };
  const ready = doc.phase === 'ready';

  useEffect(() => {
    const parent = container.current;
    const entry = getLive(doc.id);
    if (!ready || !parent || !entry) return;
    const report = (editor: EditorView) => {
      const { main } = editor.state.selection;
      const line = editor.state.doc.lineAt(main.head);
      const next = { line: line.number, column: main.head - line.from + 1, selected: Math.abs(main.to - main.from) };
      setCursor(previous => previous.line === next.line && previous.column === next.column && previous.selected === next.selected ? previous : next);
    };
    const editor = new EditorView({
      state: entry.state,
      parent,
      dispatchTransactions: (transactions, target) => {
        target.update(transactions);
        updateLiveState(doc.id, target.state);
        report(target);
      },
    });
    view.current = editor;
    report(editor);
    const scrollTop = entry.scrollTop;
    const frame = requestAnimationFrame(() => { editor.scrollDOM.scrollTop = scrollTop; });
    if (!entry.languageLoaded) {
      void loadLanguage(doc.language).then(extension => {
        if (view.current !== editor) return;
        editor.dispatch({ effects: entry.compartments.language.reconfigure(extension) });
        markLanguageLoaded(doc.id);
      }).catch(() => { /* Plain text keeps working. */ });
    }
    const save = (event: Event) => { event.stopPropagation(); latest.current.onSave(); };
    parent.addEventListener(SAVE_EVENT, save);
    return () => {
      cancelAnimationFrame(frame);
      parent.removeEventListener(SAVE_EVENT, save);
      rememberScroll(doc.id, editor.scrollDOM.scrollTop);
      updateLiveState(doc.id, editor.state);
      view.current = null;
      editor.destroy();
    };
  }, [doc.id, ready, doc.language]);

  useEffect(() => {
    if (active && ready) requestAnimationFrame(() => view.current?.focus());
  }, [active, ready, doc.id]);

  useImperativeHandle(ref, () => ({
    docId: doc.id,
    replaceText: file => {
      const editor = view.current;
      const entry = getLive(doc.id);
      if (!editor || !entry) return;
      editor.dispatch({
        changes: { from: 0, to: editor.state.doc.length, insert: file.text },
        effects: entry.compartments.readOnly.reconfigure(readOnlyExtension(file.readonly)),
      });
      markReloaded(doc.id, file, editor.state);
    },
    focus: () => view.current?.focus(),
  }), [doc.id]);

  const status = doc.readonly ? '只读' : doc.saving ? '正在保存…' : doc.dirty ? '未保存' : doc.error ? '保存失败' : '已保存';
  const canSave = ready && !doc.readonly && !doc.saving && !offline;

  return <div className="remote-editor" data-remote-editor={doc.path} data-editor-dirty={doc.dirty || undefined}>
    <div className="remote-editor-toolbar">
      <span className="remote-editor-path" title={doc.path} dir="rtl"><bdi>{doc.path}</bdi></span>
      {doc.readonly && <span className="remote-editor-badge" data-tone="readonly"><Lock aria-hidden="true" />只读</span>}
      {doc.sudo && <span className="remote-editor-badge" data-tone="sudo" title="以 root 身份读取，保存前会再次确认" data-editor-sudo><ShieldAlert aria-hidden="true" />sudo</span>}
      <ActionTooltip label="查找和替换 (⌘F)"><Button variant="outline" size="icon-sm" aria-label="查找和替换" disabled={!ready}
        onClick={() => { const editor = view.current; if (editor) { openSearchPanel(editor); } }} data-editor-find><Search /></Button></ActionTooltip>
      <ActionTooltip label="从服务器重新载入"><Button variant="outline" size="icon-sm" aria-label="从服务器重新载入" disabled={!ready || doc.saving || !!offline}
        onClick={onReload} data-editor-reload><RefreshCw /></Button></ActionTooltip>
      <Button size="sm" className="gap-1.5" disabled={!canSave || !doc.dirty} onClick={onSave} aria-keyshortcuts="Meta+S" data-editor-save>
        <Save />{doc.saving ? '保存中…' : '保存'}</Button>
    </div>
    {offline && <div className="remote-editor-banner" role="alert" data-editor-offline>
      <TriangleAlert aria-hidden="true" /><span className="min-w-0 flex-1 break-words">{offline.message}。修改仍保留在这里，重新连接后即可保存。</span>
      <Button size="sm" variant="outline" disabled={offline.busy} onClick={offline.onReconnect}>{offline.busy ? '连接中…' : '重新连接'}</Button>
    </div>}
    {doc.readonly && !offline && <div className="remote-editor-banner" data-tone="info" data-editor-readonly>
      <Lock aria-hidden="true" /><span className="min-w-0 flex-1">当前用户没有这个文件的写权限，只能查看。</span>
      {onSudo && <Button size="sm" variant="outline" className="gap-1.5" onClick={onSudo} data-editor-use-sudo><ShieldAlert />使用 sudo 编辑</Button>}
    </div>}
    <div className="h1-group remote-editor-surface">
      {ready ? <div ref={container} className="remote-editor-host" />
        : <div className="sftp-state" role="status"><RefreshCw className="size-5 text-muted-foreground motion-safe:animate-spin" aria-hidden="true" /><p>正在读取 {doc.name}…</p></div>}
    </div>
    <footer className="remote-editor-status" aria-label="编辑器状态">
      <span className="truncate" title={doc.path}>{doc.hostName}:{doc.path}</span>
      <span className="ml-auto tabular-nums">{cursorLabel(cursor.line, cursor.column)}{cursor.selected ? `（已选 ${cursor.selected}）` : ''}</span>
      <span data-editor-language>{languageLabels[doc.language]}</span>
      <span data-editor-eol title={doc.mixedEol ? '文件原本混用了多种换行符，保存时会统一' : '换行符'}>{eolLabel(doc.eol, doc.mixedEol)}</span>
      <span data-editor-encoding>{encodingLabel(doc.bom)}</span>
      <span data-editor-state={doc.readonly ? 'readonly' : doc.saving ? 'saving' : doc.dirty ? 'dirty' : doc.error ? 'error' : 'saved'}
        title={doc.error}>{status}</span>
    </footer>
  </div>;
});
