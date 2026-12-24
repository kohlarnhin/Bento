import type { DragDropEvent } from '@tauri-apps/api/webview';

type Position = Extract<DragDropEvent, { position: unknown }>['position'];

const mac = typeof navigator !== 'undefined' && /Mac/u.test(navigator.userAgent);

/**
 * Where a Finder drag is, in the CSS pixels getBoundingClientRect uses.
 * Tauri types the position as physical pixels, but on macOS wry hands over the NSView point
 * (already logical) without scaling it, so dividing by the Retina scale there put the point at
 * half its real place and only a small part of a drop zone reacted. Other platforms are physical.
 */
export function dropPoint(position: Position): { x: number; y: number } {
  const scale = mac ? 1 : window.devicePixelRatio || 1;
  return { x: position.x / scale, y: position.y / scale };
}
