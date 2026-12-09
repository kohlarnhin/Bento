import type { SftpEntry, SftpTreePlan, SftpTreeSummary, SshHost, SshHostDraft, SshImportResult, TermiusScan } from '../types';
import { pinyinMatcher } from './pinyinSearch.ts';
import { substringMatch } from './sidebarModel.ts';

/** Terminals of a remote host are keyed `ssh:<host id>` in the terminal registry. */
export const REMOTE_TERMINAL_PREFIX = 'ssh:';
export const remoteTerminalId = (hostId: string) => REMOTE_TERMINAL_PREFIX + hostId;
export const isRemoteTerminal = (projectId: string) => projectId.startsWith(REMOTE_TERMINAL_PREFIX);

/** `user@host:port`, leaving out what ssh would default (an empty user, port 22). */
export function hostTarget(host: Pick<SshHost, 'address' | 'port' | 'username'>): string {
  const address = host.address.includes(':') ? `[${host.address}]` : host.address;
  const user = host.username ? `${host.username}@` : '';
  return host.port === 22 ? `${user}${address}` : `${user}${address}:${host.port}`;
}

export function emptyHostDraft(): SshHostDraft {
  return { name: '', address: '', port: 22, username: '', auth: 'auto', keyPath: null, configAlias: null, group: null };
}

export function hostToDraft(host: SshHost): SshHostDraft {
  return {
    name: host.name, address: host.address, port: host.port, username: host.username, auth: host.auth,
    keyPath: host.keyPath ?? null, configAlias: host.configAlias ?? null, group: host.group ?? null,
  };
}

/** The port field: empty means 22; anything else must be 1–65535. */
export function parsePort(text: string): number | null {
  const value = text.trim();
  if (!value) return 22;
  if (!/^\d{1,5}$/u.test(value)) return null;
  const port = Number(value);
  return port >= 1 && port <= 65535 ? port : null;
}

const badToken = (value: string) => value.startsWith('-') || /[\s\p{Cc}]/u.test(value);

/** Mirrors the checks the backend makes, so the form can explain a problem before saving. */
export function validateHostDraft(draft: SshHostDraft): string | null {
  let address = draft.address.trim();
  if (address.startsWith('[') && address.endsWith(']')) address = address.slice(1, -1);
  if (!address) return '请输入主机地址';
  if (badToken(address) || address.includes('@') || address.includes('/')) return '主机地址只能是域名或 IP，不能包含空格、@ 或 /，也不能以 - 开头';
  if (draft.port == null) return '端口需在 1–65535 之间';
  const user = draft.username.trim();
  if (user && (badToken(user) || user.includes('@') || user.includes(':'))) return '用户名不能包含空格、@ 或 :，也不能以 - 开头';
  if (draft.auth === 'key' && !draft.keyPath?.trim()) return '请选择私钥文件';
  if ([...draft.name.trim()].length > 60) return '名称最多 60 个字符';
  if ([...(draft.group?.trim() ?? '')].length > 40) return '分组名称最多 40 个字符';
  return null;
}

/** Counts for the Termius import summary: hosts Bento can save, and how many of them are new. */
export function termiusStats(scan: Pick<TermiusScan, 'candidates'>): { hosts: number; fresh: number } {
  const importable = scan.candidates.filter(item => item.importable);
  return { hosts: importable.length, fresh: importable.filter(item => !item.exists).length };
}

/** The toast after an import. */
export function importSummary(result: SshImportResult): string {
  const added = result.added.length;
  const updated = result.updated.length;
  if (added && updated) return `已导入 ${added} 台，更新 ${updated} 台主机`;
  if (updated) return `已更新 ${updated} 台主机`;
  return added ? `已导入 ${added} 台主机` : '没有需要导入的主机';
}

export interface HostMatch { host: SshHost; name: number[]; target: number[]; rank: number }

/** Hosts for the ⌘P palette: name matches first, then the user@address target, group or ssh alias,
 * then pinyin. An empty query lists every host in saved order. */
export function searchHosts(hosts: SshHost[], query: string): HostMatch[] {
  const text = query.trim();
  if (!text) return hosts.map(host => ({ host, name: [], target: [], rank: 0 }));
  const matchesPinyin = pinyinMatcher(text);
  return hosts.flatMap((host, index) => {
    const name = substringMatch(host.name, text);
    const target = substringMatch(hostTarget(host), text);
    const other = [host.group, host.configAlias].some(value => value && substringMatch(value, text));
    const rank = name ? (name.indices[0] === 0 ? 0 : 1) : target ? 2 : other ? 3 : matchesPinyin(host.name, host) ? 4 : -1;
    return rank < 0 ? [] : [{ host, name: name?.indices ?? [], target: target?.indices ?? [], rank, index }];
  }).sort((a, b) => a.rank - b.rank || a.index - b.index).map(({ index: _index, ...match }) => match);
}

export function formatSize(bytes: number | null | undefined): string {
  if (bytes == null) return '—';
  if (bytes < 1024) return `${bytes} B`;
  const units = ['KB', 'MB', 'GB', 'TB'];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) { value /= 1024; unit++; }
  return `${value >= 100 ? Math.round(value) : value.toFixed(1).replace(/\.0$/u, '')} ${units[unit]}`;
}

/** `drwxr-xr-x` from a POSIX mode; the type letter comes from the entry kind. */
export function formatMode(mode: number | null | undefined, kind: SftpEntry['kind'], link = false): string {
  if (mode == null) return '—';
  const type = link ? 'l' : kind === 'dir' ? 'd' : '-';
  const bits = 'rwxrwxrwx';
  let text = type;
  for (let index = 0; index < 9; index++) text += mode & (1 << (8 - index)) ? bits[index] : '-';
  return text;
}

const pad = (value: number) => String(value).padStart(2, '0');

/** Seconds since the epoch, as `MM-DD HH:mm` this year or `YYYY-MM-DD` otherwise. */
export function formatModified(seconds: number | null | undefined, now = new Date()): string {
  if (seconds == null) return '—';
  const date = new Date(seconds * 1000);
  if (date.getFullYear() === now.getFullYear()) {
    return `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`;
  }
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

export function joinRemote(dir: string, name: string): string {
  if (!dir) return name;
  return dir.endsWith('/') ? dir + name : `${dir}/${name}`;
}

/** The parent of an absolute remote path; null at the root. */
export function parentPath(path: string): string | null {
  const trimmed = path.length > 1 ? path.replace(/\/+$/u, '') : path;
  if (trimmed === '/' || !trimmed.includes('/')) return null;
  const parent = trimmed.slice(0, trimmed.lastIndexOf('/'));
  return parent || '/';
}

export interface Crumb { name: string; path: string }

export function breadcrumbs(path: string): Crumb[] {
  const parts = path.split('/').filter(Boolean);
  const crumbs: Crumb[] = [{ name: '/', path: '/' }];
  let current = '';
  for (const part of parts) {
    current += '/' + part;
    crumbs.push({ name: part, path: current });
  }
  return crumbs;
}

export function visibleEntries(entries: SftpEntry[], showHidden: boolean): SftpEntry[] {
  return showHidden ? entries : entries.filter(entry => !entry.name.startsWith('.'));
}

export function validateEntryName(name: string): string | null {
  const value = name.trim();
  if (!value) return '请输入名称';
  if (value === '.' || value === '..' || value.includes('/') || value.includes('\0')) return '名称不能是 . 或 ..，也不能包含 /';
  if (new TextEncoder().encode(value).length > 255) return '名称过长';
  return null;
}

/** The last component of a local path. */
export function baseName(path: string): string {
  return path.split(/[/\\]/u).filter(Boolean).at(-1) ?? path;
}

/** The transfer row's name for the paths chosen at once. */
export function batchName(paths: string[]): string {
  const names = paths.map(baseName);
  return names.length > 1 ? `「${names[0]}」等 ${names.length} 项` : names[0] ?? '';
}

/** The backend's reason for an existing file the user chose not to overwrite. */
export const EXISTS_SKIPPED = '目标位置已有同名文件，按你的选择跳过';

/** How many existing files are listed one by one (with a checkbox each) before choosing. */
export const CONFLICT_LIST_LIMIT = 200;

export type Selection = 'all' | 'none' | 'some';
export function selectionState(total: number, chosen: number): Selection {
  return chosen === 0 ? 'none' : chosen >= total ? 'all' : 'some';
}

/** The run's `overwrite` argument: null overwrites every existing file, a list only those. */
export function overwriteChoice(conflicts: string[], chosen: ReadonlySet<string>): string[] | null {
  return conflicts.every(path => chosen.has(path)) ? null : conflicts.filter(path => chosen.has(path));
}

/** Files the run will copy once the user answered about the existing ones. */
export function filesToCopy(plan: Pick<SftpTreePlan, 'files' | 'conflicts'>, overwrite: string[] | null): number {
  return plan.files - plan.conflicts.length + (overwrite?.length ?? plan.conflicts.length);
}

/** "12 / 340 个文件 · 1.2 MB / 30 MB" for a running folder transfer; "已找到 N 个文件" while scanning. */
export function treeProgressText(files: [number, number] | undefined, done: number, total: number | null, scanning = false): string {
  if (scanning || !files) return files ? `正在统计… 已找到 ${files[0]} 个文件` : '正在统计…';
  const bytes = total ? ` · ${formatSize(done)} / ${formatSize(total)}` : '';
  return `${files[0]} / ${files[1]} 个文件${bytes}`;
}

export interface SummaryCounts { failed: number; skipped: number; chosen: number }
/** Failures, items left out (links, special files) and existing files the user chose to keep. */
export function summaryCounts(summary: Pick<SftpTreeSummary, 'failed' | 'skipped'>): SummaryCounts {
  const chosen = summary.skipped.filter(item => item.reason === EXISTS_SKIPPED).length;
  return { failed: summary.failed.length, skipped: summary.skipped.length - chosen, chosen };
}

/** The short result on a finished transfer row. */
export function treeResultText(summary: SftpTreeSummary): string {
  const { failed } = summaryCounts(summary);
  if (summary.cancelled) return `已取消 · 完成 ${summary.files} / ${summary.filesTotal} 个文件`;
  if (failed) return `${summary.files} 个完成，${failed} 个失败`;
  return `完成 · ${summary.files} 个文件`;
}

/** Title of the result details. */
export function summaryTitle(direction: 'up' | 'down', summary: SftpTreeSummary): string {
  const verb = direction === 'up' ? '上传' : '下载';
  if (summary.cancelled) return `已取消${verb}（完成 ${summary.files} / ${summary.filesTotal} 个文件）`;
  const { failed } = summaryCounts(summary);
  return failed ? `${verb}完成：${summary.files} 个成功，${failed} 个失败` : `${verb}完成：${summary.files} 个文件`;
}

/** Whether a sudo retry could help: some item failed for lack of permission. */
export const hasPermissionFailure = (summary: Pick<SftpTreeSummary, 'failed'>) =>
  summary.failed.some(item => item.reason.startsWith('权限不足'));

export function transferPercent(done: number, total: number | null | undefined): number | null {
  if (!total) return total === 0 ? 100 : null;
  return Math.min(100, Math.floor((done / total) * 100));
}

/** The SFTP permission error (the backend's 权限不足 prefix); the file view offers sudo for it. */
export const isPermissionError = (error: unknown) => String(error).startsWith('权限不足');

/** sudo mode ended (reconnected or switched off) before an operation that needed it. */
export const isSudoExpired = (error: unknown) => String(error).startsWith('sudo 模式已失效');

/** A path typed into the file view's path bar: absolute or starting with ~. Mirrors the backend. */
export function validateTypedPath(text: string): string | null {
  const value = text.trim();
  if (!value) return '请输入路径';
  if (!(value.startsWith('/') || value === '~' || value.startsWith('~/'))) return '请输入以 / 或 ~ 开头的完整路径';
  if (value.includes('\0')) return '路径无效';
  return null;
}

/** Title of the confirmation shown before each write in sudo mode. */
export function sudoWriteTitle(action: string, count: number): string {
  return count > 1 ? `以 root 身份${action} ${count} 项？` : `以 root 身份${action}？`;
}

/** True for an error that means the SFTP connection is gone (the backend's 连接已断开 prefix). */
export const isDisconnectedError = (error: unknown) => String(error).startsWith('连接已断开');
