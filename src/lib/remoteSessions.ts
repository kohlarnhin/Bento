/** Hosts whose file view holds an SFTP connection. The connection outlives the view (the backend keeps it
 * until it drops or the host is deleted), so the mark stays until the view reports it gone. */
let connected: ReadonlySet<string> = new Set();
const listeners = new Set<() => void>();

export function setFilesConnected(hostId: string, on: boolean) {
  if (connected.has(hostId) === on) return;
  const next = new Set(connected);
  if (on) next.add(hostId); else next.delete(hostId);
  connected = next;
  for (const listener of listeners) listener();
}

export const getFilesConnected = () => connected;

export function subscribeFilesConnected(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}
