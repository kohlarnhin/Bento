import { invoke } from '@tauri-apps/api/core';
import type { EditorState, Text } from '@codemirror/state';
import { detectLanguage, fileName, MAX_OPEN_EDITORS, type EditorLanguage, type LineEnding } from './remoteEditor';
import type { EditorCompartments } from './remoteEditorSetup';

/** Open remote files, kept outside React so edits (and undo history) survive switching hosts and projects. */

export interface EditorVersion { size: number; modified: number | null; hash: string }

export interface RemoteTextFile {
  path: string;
  text: string;
  eol: LineEnding;
  mixedEol: boolean;
  bom: boolean;
  readonly: boolean;
  permissions: number | null;
  version: EditorVersion;
}

export type SaveOutcome = { status: 'saved'; version: EditorVersion; atomic: boolean } | { status: 'conflict'; deleted: boolean };

export interface RemoteDoc {
  id: string;
  hostId: string;
  hostName: string;
  path: string;
  name: string;
  language: EditorLanguage;
  phase: 'loading' | 'ready';
  eol: LineEnding;
  mixedEol: boolean;
  bom: boolean;
  readonly: boolean;
  version: EditorVersion | null;
  dirty: boolean;
  saving: boolean;
  /** Opened in sudo mode: read and saved as root. */
  sudo?: boolean;
  /** Set when the last save or reload failed for a reason other than a conflict. */
  error?: string;
}

export interface EditorsSnapshot {
  docs: RemoteDoc[];
  /** The tab shown per host: a doc id, or null for the file list. */
  active: Record<string, string | null>;
  /** A doc whose close is waiting for 保存 / 不保存 / 取消. */
  closing: string | null;
}

interface Live { state: EditorState; saved: Text; compartments: EditorCompartments; scrollTop: number; languageLoaded: boolean }

let snapshot: EditorsSnapshot = { docs: [], active: {}, closing: null };
const live = new Map<string, Live>();
const listeners = new Set<() => void>();
let lastReported = '';

function emit(next: Partial<EditorsSnapshot>) {
  snapshot = { ...snapshot, ...next };
  for (const listener of listeners) listener();
  reportUnsaved();
}

function reportUnsaved() {
  const files = snapshot.docs.filter(doc => doc.dirty).map(doc => `${doc.hostName}: ${doc.path}`);
  const key = files.join('\n');
  if (key === lastReported) return;
  lastReported = key;
  // Only the main window has editors; a failed report is retried with the next change.
  void invoke('remote_editor_unsaved', { files }).catch(() => { lastReported = '\u0000'; });
}

function patch(id: string, changes: Partial<RemoteDoc>) {
  if (!snapshot.docs.some(doc => doc.id === id)) return;
  emit({ docs: snapshot.docs.map(doc => doc.id === id ? { ...doc, ...changes } : doc) });
}

export const subscribeEditors = (listener: () => void) => { listeners.add(listener); return () => { listeners.delete(listener); }; };
export const getEditorsSnapshot = () => snapshot;
export const getDoc = (id: string) => snapshot.docs.find(doc => doc.id === id);
export const getLive = (id: string): Live | undefined => live.get(id);
export const hostDocs = (hostId: string) => snapshot.docs.filter(doc => doc.hostId === hostId);
export const activeEditor = (hostId: string) => snapshot.active[hostId] ?? null;
export const hasUnsaved = (hostId: string) => snapshot.docs.some(doc => doc.hostId === hostId && doc.dirty);

export function setActiveEditor(hostId: string, id: string | null) {
  if ((snapshot.active[hostId] ?? null) === id) return;
  emit({ active: { ...snapshot.active, [hostId]: id } });
}

/** Called by the mounted editor on every transaction; re-renders only when 未保存 changes. */
export function updateLiveState(id: string, state: EditorState) {
  const entry = live.get(id);
  if (!entry) return;
  const sameText = entry.state.doc === state.doc;
  entry.state = state;
  // Selection-only updates cannot change 未保存; skip comparing a large document.
  if (sameText) return;
  const dirty = !state.doc.eq(entry.saved);
  if (getDoc(id)?.dirty !== dirty) patch(id, { dirty });
}

export function rememberScroll(id: string, scrollTop: number) {
  const entry = live.get(id);
  if (entry) entry.scrollTop = scrollTop;
}

export function markLanguageLoaded(id: string) {
  const entry = live.get(id);
  if (entry) entry.languageLoaded = true;
}

/** CodeMirror loads with the first opened file, keeping it out of the main bundle. */
const loadSetup = () => import('./remoteEditorSetup');

async function applyFile(id: string, file: RemoteTextFile) {
  const { createEditorState, editorCompartments } = await loadSetup();
  const newline = file.text.indexOf('\n');
  const firstLine = file.text.slice(0, newline < 0 ? 200 : Math.min(200, newline));
  const doc = getDoc(id);
  if (!doc) return;
  const compartments = live.get(id)?.compartments ?? editorCompartments();
  const state = createEditorState(file.text, file.readonly, compartments);
  live.set(id, { state, saved: state.doc, compartments, scrollTop: 0, languageLoaded: false });
  patch(id, {
    phase: 'ready', eol: file.eol, mixedEol: file.mixedEol, bom: file.bom, readonly: file.readonly, version: file.version,
    dirty: false, error: undefined, language: detectLanguage(file.path, firstLine),
  });
}

export type OpenResult = { ok: true; id: string } | { ok: false; error: unknown };

/** Opens `path` in a new tab (or shows its existing tab) and loads it; `sudo` reads it as root. */
export async function openRemoteFile(host: { id: string; name: string }, path: string, sudo = false): Promise<OpenResult> {
  const existing = snapshot.docs.find(doc => doc.hostId === host.id && doc.path === path);
  if (existing) { setActiveEditor(host.id, existing.id); return { ok: true, id: existing.id }; }
  if (hostDocs(host.id).length >= MAX_OPEN_EDITORS) return { ok: false, error: `最多同时打开 ${MAX_OPEN_EDITORS} 个文件，请先关闭一些` };
  const id = crypto.randomUUID();
  const doc: RemoteDoc = {
    id, hostId: host.id, hostName: host.name, path, name: fileName(path), language: detectLanguage(path), phase: 'loading',
    eol: 'lf', mixedEol: false, bom: false, readonly: false, version: null, dirty: false, saving: false, sudo,
  };
  emit({ docs: [...snapshot.docs, doc], active: { ...snapshot.active, [host.id]: id } });
  try {
    const file = await invoke<RemoteTextFile>('sftp_read_text', { hostId: host.id, path, sudo });
    await applyFile(id, file);
    return { ok: true, id };
  } catch (error) {
    closeDoc(id);
    return { ok: false, error };
  }
}

/** Removes a tab, discarding unsaved edits; the neighbour tab (or the file list) is shown. */
export function closeDoc(id: string) {
  const doc = getDoc(id);
  if (!doc) return;
  live.delete(id);
  const siblings = hostDocs(doc.hostId);
  const index = siblings.findIndex(item => item.id === id);
  const neighbour = siblings[index + 1] ?? siblings[index - 1];
  const active = snapshot.active[doc.hostId] === id ? { ...snapshot.active, [doc.hostId]: neighbour && neighbour.id !== id ? neighbour.id : null } : snapshot.active;
  emit({ docs: snapshot.docs.filter(item => item.id !== id), active, closing: snapshot.closing === id ? null : snapshot.closing });
}

/** Asks before closing a tab with unsaved edits. */
export function requestCloseDoc(id: string) {
  const doc = getDoc(id);
  if (!doc || doc.saving) return;
  if (doc.dirty) emit({ closing: id });
  else closeDoc(id);
}

export function cancelClose() {
  if (snapshot.closing) emit({ closing: null });
}

export function closeHostDocs(hostId: string) {
  for (const doc of hostDocs(hostId)) live.delete(doc.id);
  const { [hostId]: _removed, ...active } = snapshot.active;
  emit({ docs: snapshot.docs.filter(doc => doc.hostId !== hostId), active, closing: getDoc(snapshot.closing ?? '')?.hostId === hostId ? null : snapshot.closing });
}

export function renameHostDocs(hostId: string, hostName: string) {
  if (!snapshot.docs.some(doc => doc.hostId === hostId && doc.hostName !== hostName)) return;
  emit({ docs: snapshot.docs.map(doc => doc.hostId === hostId ? { ...doc, hostName } : doc) });
}

/** Saves the editor text. With `force` it overwrites a file someone else changed. */
export async function saveDoc(id: string, force = false): Promise<SaveOutcome> {
  const doc = getDoc(id);
  const entry = live.get(id);
  if (!doc || !entry || doc.phase !== 'ready') throw new Error('文件尚未载入');
  if (doc.readonly) throw new Error('这个文件是只读的，无法保存');
  if (doc.saving) throw new Error('正在保存，请稍候');
  const sent = entry.state.doc;
  patch(id, { saving: true, error: undefined });
  try {
    const outcome = await invoke<SaveOutcome>('sftp_write_text', {
      hostId: doc.hostId, path: doc.path, text: sent.toString(), eol: doc.eol, bom: doc.bom, expected: force ? null : doc.version,
      sudo: !!doc.sudo,
    });
    const current = live.get(id);
    if (outcome.status === 'saved' && current) {
      current.saved = sent;
      // A save writes one line-ending style; a mixed file is uniform from now on.
      patch(id, { saving: false, version: outcome.version, mixedEol: false, dirty: !current.state.doc.eq(sent) });
    } else patch(id, { saving: false });
    return outcome;
  } catch (error) {
    patch(id, { saving: false, error: String(error) });
    throw error;
  }
}

/** Reads the file again. Returns the new text for the mounted editor to apply (keeping undo history). */
export async function reloadDoc(id: string): Promise<RemoteTextFile> {
  const doc = getDoc(id);
  if (!doc) throw new Error('文件已关闭');
  const file = await invoke<RemoteTextFile>('sftp_read_text', { hostId: doc.hostId, path: doc.path, sudo: !!doc.sudo });
  return file;
}

/** Switches a tab to reading and saving as root (it is reloaded right after). */
export function setDocSudo(id: string, sudo: boolean) {
  patch(id, { sudo });
}

/** After the mounted editor replaced its text with `file`, record it as the saved version. */
export function markReloaded(id: string, file: RemoteTextFile, state: EditorState) {
  const entry = live.get(id);
  if (!entry) return;
  entry.state = state;
  entry.saved = state.doc;
  patch(id, { eol: file.eol, mixedEol: file.mixedEol, bom: file.bom, readonly: file.readonly, version: file.version, dirty: false, error: undefined });
}
