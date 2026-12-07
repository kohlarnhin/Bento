/** 「窗口大小」tiers. The sizes themselves are computed in Rust (window_size/tiers.rs) for the current screen. */
export type WindowSizeTier = 'standard' | 'large' | 'largest';

export interface WindowSizeTierInfo {
  tier: WindowSizeTier;
  label: string;
  width: number;
  height: number;
  /** False when this screen is too small for the tier, so it equals the tier below. */
  available: boolean;
}

export interface WindowSizeState {
  tier: WindowSizeTier;
  tiers: WindowSizeTierInfo[];
}

export const WINDOW_SIZE_TIERS: readonly { value: WindowSizeTier; label: string; shortcut: string }[] = [
  { value: 'standard', label: '标准', shortcut: '⌃⌘1' },
  { value: 'large', label: '较大', shortcut: '⌃⌘2' },
  { value: 'largest', label: '最大', shortcut: '⌃⌘3' },
];

export function isWindowSizeTier(value: unknown): value is WindowSizeTier {
  return WINDOW_SIZE_TIERS.some(item => item.value === value);
}

/** ⌃⌘1 / ⌃⌘2 / ⌃⌘3, matched on the physical key so keyboard layouts and Shift-less digits agree. */
export function windowSizeShortcut(event: Pick<KeyboardEvent, 'metaKey' | 'ctrlKey' | 'altKey' | 'shiftKey' | 'code' | 'key'>): WindowSizeTier | null {
  if (!event.metaKey || !event.ctrlKey || event.altKey || event.shiftKey) return null;
  const digit = /^Digit([1-3])$/.exec(event.code)?.[1] ?? (/^[1-3]$/.test(event.key) ? event.key : undefined);
  return digit ? WINDOW_SIZE_TIERS[Number(digit) - 1].value : null;
}

/** Tooltip / description for a tier on the current screen. */
export function describeWindowSizeTier(info: WindowSizeTierInfo | undefined): string | undefined {
  if (!info) return undefined;
  return info.available ? `${info.width} × ${info.height}` : '当前屏幕放不下更大的窗口，与上一档相同';
}
