import type { SshHost } from '../types';
import { savedSidebarFilter, type SidebarFilter } from './sidebarModel.ts';

/** The sidebar shows one space at a time: local projects, or SSH hosts (only with the module on). */
export type SidebarSpace = 'projects' | 'hosts';
/** Filters of the host space. */
export type HostFilter = 'all' | 'connected';

export const SIDEBAR_SPACE_KEY = 'bento.sidebar.space';
export const HOST_FILTER_KEY = 'bento.sidebar.hostFilter';
export const PINNED_HOSTS_KEY = 'bento.sidebar.pinnedHosts';
export const HOST_GROUPS_COLLAPSED_KEY = 'bento.sidebar.hostGroupsCollapsed';
/** Before v0.6.9 the host list was the 「SSH」 filter of the project list, stored as this value. */
const LEGACY_REMOTE_FILTER = 'remote';
/** ⌘⇧H, also in the Window menu. */
export const SPACE_SHORTCUT_LABEL = '⌘⇧H';

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

export const savedSpace = (value: string | null): SidebarSpace => value === 'hosts' ? 'hosts' : 'projects';
export const savedHostFilter = (value: string | null): HostFilter => value === 'connected' ? 'connected' : 'all';

/**
 * Reads the sidebar state saved by this or an older version. A user who left v0.6.8 on the 「SSH」
 * filter lands in the host space with the project filter reset to 全部; the old value is rewritten
 * so it never comes back.
 */
export function loadSidebarState(storage: StorageLike | undefined): { space: SidebarSpace; projectFilter: SidebarFilter; hostFilter: HostFilter } {
  const read = (key: string) => { try { return storage?.getItem(key) ?? null; } catch { return null; } };
  const write = (key: string, value: string) => { try { storage?.setItem(key, value); } catch { /* In-memory fallback. */ } };
  const legacyFilter = read('bento.sidebar.filter');
  let space = savedSpace(read(SIDEBAR_SPACE_KEY));
  if (legacyFilter === LEGACY_REMOTE_FILTER) {
    space = 'hosts';
    write('bento.sidebar.filter', 'all');
    write(SIDEBAR_SPACE_KEY, space);
  }
  return { space, projectFilter: savedSidebarFilter(legacyFilter), hostFilter: savedHostFilter(read(HOST_FILTER_KEY)) };
}

/**
 * The 「远程主机（SSH）」 module switch. Unset (first launch of v0.6.9 or later) it is decided once
 * from the saved hosts — on with any host, off without — and saved, so it never changes by itself again.
 * Returns null while the host count is still unknown.
 */
export function resolveRemoteModule(saved: boolean | null | undefined, hostCount: number | null): { enabled: boolean; persist: boolean } | null {
  if (typeof saved === 'boolean') return { enabled: saved, persist: false };
  if (hostCount === null) return null;
  return { enabled: hostCount > 0, persist: true };
}

/** The space actually shown: the host space only exists with the module on. */
export const effectiveSpace = (space: SidebarSpace, moduleOn: boolean): SidebarSpace => moduleOn ? space : 'projects';

/** What each space keeps while the other one is shown. */
export interface SpaceMemory { projects: string; hosts: string }
export const emptySpaceMemory: SpaceMemory = { projects: '', hosts: '' };
/** `memory` with `space`'s search set; the other space keeps its own. */
export const withSearch = (memory: SpaceMemory, space: SidebarSpace, query: string): SpaceMemory =>
  memory[space] === query ? memory : { ...memory, [space]: query };

/** Hosts that have something open: a live SSH terminal or a connected file view. */
export function activeHostIds(hosts: readonly SshHost[], terminalHostIds: Iterable<string>, fileHostIds: Iterable<string>): Set<string> {
  const known = new Set(hosts.map(host => host.id));
  const active = new Set<string>();
  for (const id of [...terminalHostIds, ...fileHostIds]) if (known.has(id)) active.add(id);
  return active;
}

export interface HostHeading {
  /** `pinned`, `ungrouped`, or `group:<full path>`. */
  id: string;
  name: string;
  /** 0 for top-level headings, 1+ for nested Termius groups (「父/子」). */
  depth: number;
  /** Ids of the enclosing group headings, outermost first; hidden while any of them is collapsed. */
  ancestors: string[];
  /** Hosts directly under this heading. */
  hosts: SshHost[];
  /** Hosts under this heading and every nested group. */
  total: number;
}

/** Splits a stored group name into its 「父/子」 path, dropping empty parts. */
export function groupPath(group: string | null | undefined): string[] {
  return (group ?? '').split('/').map(part => part.trim()).filter(Boolean);
}

function hostMatches(host: SshHost, needle: string) {
  return [host.name, host.address, host.username, host.configAlias ?? '', host.group ?? '']
    .some(value => value.toLowerCase().includes(needle));
}

interface GroupNode { name: string; path: string; hosts: SshHost[]; children: Map<string, GroupNode> }

/**
 * The host space list: 置顶 first, then groups by name (nested 「父/子」 groups under their parent),
 * then 未分组. Hosts keep their saved order inside a heading. Without any group or pin the list has
 * no headings at all. `query` matches name, address, user, ssh alias and group.
 */
export function hostHeadings(hosts: readonly SshHost[], options: { query?: string; filter?: HostFilter; active?: ReadonlySet<string>; pinned?: ReadonlySet<string> } = {}): HostHeading[] {
  const needle = (options.query ?? '').trim().toLowerCase();
  const pinned = options.pinned ?? new Set<string>();
  const anyStructure = hosts.some(host => pinned.has(host.id) || groupPath(host.group).length > 0);
  const visible = hosts.filter(host => (!needle || hostMatches(host, needle))
    && (options.filter !== 'connected' || !!options.active?.has(host.id)));
  if (!anyStructure) return visible.length ? [{ id: 'ungrouped', name: '主机', depth: 0, ancestors: [], hosts: visible, total: visible.length }] : [];
  const headings: HostHeading[] = [];
  const pinnedHosts = visible.filter(host => pinned.has(host.id));
  if (pinnedHosts.length) headings.push({ id: 'pinned', name: '置顶', depth: 0, ancestors: [], hosts: pinnedHosts, total: pinnedHosts.length });
  const root: GroupNode = { name: '', path: '', hosts: [], children: new Map() };
  const ungrouped: SshHost[] = [];
  for (const host of visible) {
    if (pinned.has(host.id)) continue;
    const parts = groupPath(host.group);
    if (!parts.length) { ungrouped.push(host); continue; }
    let node = root;
    for (const part of parts) {
      let child = node.children.get(part);
      if (!child) { child = { name: part, path: node.path ? `${node.path}/${part}` : part, hosts: [], children: new Map() }; node.children.set(part, child); }
      node = child;
    }
    node.hosts.push(host);
  }
  const count = (node: GroupNode): number => node.hosts.length + [...node.children.values()].reduce((sum, child) => sum + count(child), 0);
  const walk = (node: GroupNode, depth: number, ancestors: string[]) => {
    for (const child of [...node.children.values()].sort((a, b) => a.name.localeCompare(b.name, 'zh-Hans-CN'))) {
      const id = `group:${child.path}`;
      headings.push({ id, name: child.name, depth, ancestors, hosts: child.hosts, total: count(child) });
      walk(child, depth + 1, [...ancestors, id]);
    }
  };
  walk(root, 0, []);
  if (ungrouped.length) headings.push({ id: 'ungrouped', name: '未分组', depth: 0, ancestors: [], hosts: ungrouped, total: ungrouped.length });
  return headings;
}

/** Hosts in the order the host space lists them; ⌘1–9 and ↑↓ follow it. */
export const hostNavigation = (headings: readonly HostHeading[]) => headings.flatMap(heading => heading.hosts);

/** Saved ids (pinned hosts, collapsed groups) as a set; anything unreadable is empty. */
export function savedIdSet(value: string | null): Set<string> {
  try {
    const parsed: unknown = JSON.parse(value ?? '[]');
    return new Set(Array.isArray(parsed) ? parsed.filter((item): item is string => typeof item === 'string') : []);
  } catch { return new Set(); }
}

export const toggled = (set: ReadonlySet<string>, id: string): Set<string> => {
  const next = new Set(set);
  if (next.has(id)) next.delete(id); else next.add(id);
  return next;
};

/** What the ⌘P 「操作」 group acts on. */
export type PaletteTarget<P, H> = { kind: 'project'; project: P } | { kind: 'host'; host: H } | null;

/**
 * The palette's actions follow, in order: the result the user moved to, the top result while typing,
 * and otherwise whatever is selected in Bento (a host when a host is open).
 */
export function paletteTarget<P, H>(options: { chosen?: PaletteTarget<P, H>; query: string; top?: PaletteTarget<P, H>; current: PaletteTarget<P, H> }): PaletteTarget<P, H> {
  if (options.chosen) return options.chosen;
  if (options.query.trim() && options.top) return options.top;
  return options.current ?? options.top ?? null;
}

/**
 * Result groups of ⌘P: the current space's group first. Hosts appear only with the module on;
 * before typing only the current space is listed.
 */
export function paletteGroups(space: SidebarSpace, moduleOn: boolean, query: string): ('projects' | 'hosts')[] {
  const typing = query.trim().length > 0;
  if (!moduleOn) return ['projects'];
  if (!typing) return [space];
  return space === 'hosts' ? ['hosts', 'projects'] : ['projects', 'hosts'];
}
