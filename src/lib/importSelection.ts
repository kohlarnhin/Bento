/**
 * Selection in the import dialogs (SSH config and Termius). Nothing is ticked at first; the
 * person picks hosts one by one, by group, with 全选, or with 只选新主机. Items that cannot be
 * imported (Termius skips) are never selectable and never counted.
 */
import { pinyinMatcher } from './pinyinSearch.ts';
import { groupPath } from './sidebarSpaces.ts';

export interface ImportChoice {
  key: string;
  /** Already saved in Bento: ticking it updates the saved host. */
  exists: boolean;
  /** False for an entry that cannot be imported; it shows, greyed out, but is never picked. */
  selectable: boolean;
  /** Termius group, 「父/子」 for nested groups. */
  group?: string | null;
  /** Text the search box matches: name, address, user, group, tags. */
  text: string;
}

export type CheckState = 'none' | 'some' | 'all';

const selectableKeys = (items: readonly ImportChoice[]) => items.filter(item => item.selectable).map(item => item.key);

/** The tri-state of a checkbox standing for `items` (only selectable ones count). */
export function checkState(items: readonly ImportChoice[], chosen: ReadonlySet<string>): CheckState {
  const keys = selectableKeys(items);
  const picked = keys.filter(key => chosen.has(key)).length;
  if (!keys.length || !picked) return 'none';
  return picked === keys.length ? 'all' : 'some';
}

/** Ticking a tri-state box: anything short of all selects all; all clears them. */
export function toggleAll(items: readonly ImportChoice[], chosen: ReadonlySet<string>): Set<string> {
  return setChoices(chosen, selectableKeys(items), checkState(items, chosen) !== 'all');
}

/** `chosen` with `keys` turned on or off. */
export function setChoices(chosen: ReadonlySet<string>, keys: readonly string[], on: boolean): Set<string> {
  const next = new Set(chosen);
  for (const key of keys) if (on) next.add(key); else next.delete(key);
  return next;
}

export function toggleChoice(chosen: ReadonlySet<string>, key: string): Set<string> {
  return setChoices(chosen, [key], !chosen.has(key));
}

/** 只选新主机: among `items` (the visible ones) exactly the hosts not added yet; picks outside `items` stay. */
export function chooseOnlyNew(items: readonly ImportChoice[], chosen: ReadonlySet<string>): Set<string> {
  const next = setChoices(chosen, selectableKeys(items), false);
  for (const item of items) if (item.selectable && !item.exists) next.add(item.key);
  return next;
}

/** 已选 X / 共 N over every selectable item, whatever the search shows. */
export function selectionCount(items: readonly ImportChoice[], chosen: ReadonlySet<string>): { chosen: number; total: number } {
  const keys = selectableKeys(items);
  return { chosen: keys.filter(key => chosen.has(key)).length, total: keys.length };
}

/** Items the search box keeps: every word must appear (case-insensitive); a Latin query also matches pinyin. */
export function filterChoices<T extends ImportChoice>(items: readonly T[], query: string): T[] {
  const words = query.trim().toLowerCase().split(/\s+/u).filter(Boolean);
  if (!words.length) return [...items];
  const pinyin = pinyinMatcher(query.trim());
  return items.filter(item => {
    const text = item.text.toLowerCase();
    return words.every(word => text.includes(word)) || pinyin(item.text);
  });
}

/** Selected items split into new hosts and saved hosts to update. */
export function importCounts(items: readonly Pick<ImportChoice, 'key' | 'exists' | 'selectable'>[], chosen: ReadonlySet<string>): { fresh: number; updates: number } {
  const picked = items.filter(item => item.selectable && chosen.has(item.key));
  return { fresh: picked.filter(item => !item.exists).length, updates: picked.filter(item => item.exists).length };
}

/** The import button: 导入 / 导入 2 台 / 更新 1 台 / 导入 2 台，更新 1 台. */
export function importButtonLabel({ fresh, updates }: { fresh: number; updates: number }): string {
  const parts = [fresh ? `导入 ${fresh} 台` : '', updates ? `更新 ${updates} 台` : ''].filter(Boolean);
  return parts.length ? parts.join('，') : '导入';
}

export interface ChoiceGroup<T extends ImportChoice> {
  /** `group:<full path>`, or `ungrouped`. */
  id: string;
  name: string;
  depth: number;
  /** Items directly in this group. */
  items: T[];
  /** Items in this group and every nested group (what its checkbox acts on). */
  all: T[];
}

interface Node<T> { name: string; path: string; items: T[]; children: Map<string, Node<T>> }

/**
 * Termius groups as the host space shows them: groups by name with nested 「父/子」 groups under
 * their parent, then 未分组. Items keep their order. Without any group there are no headings
 * (null), and the list stays flat.
 */
export function choiceGroups<T extends ImportChoice>(items: readonly T[]): ChoiceGroup<T>[] | null {
  if (!items.some(item => groupPath(item.group).length)) return null;
  const root: Node<T> = { name: '', path: '', items: [], children: new Map() };
  const ungrouped: T[] = [];
  for (const item of items) {
    const parts = groupPath(item.group);
    if (!parts.length) { ungrouped.push(item); continue; }
    let node = root;
    for (const part of parts) {
      let child = node.children.get(part);
      if (!child) { child = { name: part, path: node.path ? `${node.path}/${part}` : part, items: [], children: new Map() }; node.children.set(part, child); }
      node = child;
    }
    node.items.push(item);
  }
  const all = (node: Node<T>): T[] => [...node.items, ...[...node.children.values()].flatMap(all)];
  const groups: ChoiceGroup<T>[] = [];
  const walk = (node: Node<T>, depth: number) => {
    for (const child of [...node.children.values()].sort((a, b) => a.name.localeCompare(b.name, 'zh-Hans-CN'))) {
      groups.push({ id: `group:${child.path}`, name: child.name, depth, items: child.items, all: all(child) });
      walk(child, depth + 1);
    }
  };
  walk(root, 0);
  if (ungrouped.length) groups.push({ id: 'ungrouped', name: '未分组', depth: 0, items: ungrouped, all: ungrouped });
  return groups;
}

/** Show the search box once the list is long enough to need it. */
export const SEARCH_THRESHOLD = 8;
