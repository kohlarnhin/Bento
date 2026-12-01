import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke, isTauri } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';

type FolderPermission = 'desktop' | 'documents' | 'downloads';
export type Permission = 'fullDiskAccess' | FolderPermission | 'screenCapture' | 'accessibility' | 'automation';
export type PermissionStatus = 'granted' | 'denied' | 'unknown';
type PermissionsStatus = Record<Permission, PermissionStatus>;

function isFolder(permission: Permission): permission is FolderPermission {
  return permission === 'desktop' || permission === 'documents' || permission === 'downloads';
}

export function usePermissions(enabled: boolean) {
  const [statuses, setStatuses] = useState<PermissionsStatus | null>(null);
  const [unsupported, setUnsupported] = useState(() => !isTauri());
  const [folderChecks, setFolderChecks] = useState<Partial<Record<FolderPermission, PermissionStatus>>>({});
  const [screenCaptureChange, setScreenCaptureChange] = useState<PermissionStatus | null>(null);
  const [checkError, setCheckError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<{ permission: Permission; message: string } | null>(null);
  const [isChecking, setIsChecking] = useState(false);
  const [isActing, setIsActing] = useState(false);
  const latestCheck = useRef(0);
  const actionInProgress = useRef(false);

  const refresh = useCallback(async () => {
    const check = ++latestCheck.current;
    setIsChecking(true);
    try {
      const next = await invoke<PermissionsStatus>('permissions_status');
      if (check !== latestCheck.current) return;
      setStatuses(next);
      setCheckError(null);
    } catch (error) {
      if (check !== latestCheck.current) return;
      if (error === 'unsupported') setUnsupported(true);
      else setCheckError(`检查系统权限失败：${error}`);
    } finally {
      if (check === latestCheck.current) setIsChecking(false);
    }
  }, []);

  useEffect(() => {
    if (!enabled || unsupported) return;
    let active = true;
    void refresh();
    const listener = getCurrentWindow().onFocusChanged(({ payload }) => {
      if (active && payload) void refresh();
    }).catch(() => () => undefined);
    return () => {
      active = false;
      void listener.then(unlisten => unlisten()).catch(() => undefined);
    };
  }, [enabled, refresh, unsupported]);

  const getStatus = (permission: Permission): PermissionStatus => {
    const checked = statuses?.[permission] ?? 'unknown';
    if (checked === 'granted') return checked;
    if (permission === 'screenCapture') return screenCaptureChange ?? checked;
    if (isFolder(permission)) return folderChecks[permission] ?? checked;
    return checked;
  };

  const recheck = (permission: Permission) => {
    setActionError(null);
    if (isFolder(permission)) {
      // Reading a protected folder can prompt. Only an explicit request does that.
      setFolderChecks(current => ({ ...current, [permission]: 'unknown' }));
    }
    void refresh();
  };

  const runAction = async (permission: Permission, failure: string, action: () => Promise<void>) => {
    if (actionInProgress.current) return;
    actionInProgress.current = true;
    setIsActing(true);
    setActionError(null);
    try {
      await action();
    } catch (error) {
      setActionError({ permission, message: `${failure}：${error}` });
    } finally {
      actionInProgress.current = false;
      setIsActing(false);
    }
  };

  const request = (permission: Permission) => runAction(permission, '请求授权失败', async () => {
    const result = await invoke<PermissionStatus>('permission_request', { permission });
    if (isFolder(permission)) {
      setFolderChecks(current => ({ ...current, [permission]: result }));
    } else if (permission === 'screenCapture' && result !== 'unknown') {
      setScreenCaptureChange(result);
    }
    await refresh();
  });

  const openSettings = (permission: Permission) => runAction(permission, '打开系统设置失败', async () => {
    await invoke('permission_open_settings', { permission });
    if (permission === 'screenCapture' && getStatus(permission) !== 'granted') {
      setScreenCaptureChange('unknown');
    }
    if (isFolder(permission)) setFolderChecks({});
  });

  const restart = () => runAction('screenCapture', '重启 Bento 失败', () => invoke<void>('permissions_restart'));

  return {
    unsupported,
    isReady: statuses !== null,
    isChecking,
    isActing,
    checkError,
    actionError,
    screenCaptureNeedsRestart: screenCaptureChange !== null,
    getStatus,
    recheck,
    request,
    openSettings,
    restart,
  };
}

export type PermissionsController = ReturnType<typeof usePermissions>;
