import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke, isTauri } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';

type FolderPermission = 'desktop' | 'documents' | 'downloads';
export type Permission = 'fullDiskAccess' | FolderPermission | 'screenCapture' | 'accessibility' | 'automation';
export type PermissionStatus = 'granted' | 'denied' | 'unknown' | 'unavailable';
type PermissionsStatus = Record<Permission, PermissionStatus>;
type ScreenCaptureRestart = 'activate' | 'confirm' | 'recheck';

function isFolder(permission: Permission): permission is FolderPermission {
  return permission === 'desktop' || permission === 'documents' || permission === 'downloads';
}

export function usePermissions(enabled: boolean) {
  const [statuses, setStatuses] = useState<Partial<PermissionsStatus>>({});
  const [unsupported, setUnsupported] = useState(() => !isTauri());
  const [folderChecks, setFolderChecks] = useState<Partial<Record<FolderPermission, PermissionStatus>>>({});
  const [screenCaptureHint, setScreenCaptureHint] = useState<ScreenCaptureRestart | null>(null);
  const [checkError, setCheckError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<{ permission: Permission; message: string } | null>(null);
  const [isChecking, setIsChecking] = useState(false);
  const [isActing, setIsActing] = useState(false);
  const [restartRecheck, setRestartRecheck] = useState<PermissionStatus | null>(null);
  const [restartRecheckError, setRestartRecheckError] = useState<string | null>(null);
  const latestCheck = useRef(0);
  const lastAutomationAction = useRef(0);
  const checkedOnStartup = useRef(false);
  const actionInProgress = useRef(false);

  const refresh = useCallback(async () => {
    const check = ++latestCheck.current;
    setIsChecking(true);
    try {
      const next = await invoke<PermissionsStatus>('permissions_status');
      if (check !== latestCheck.current) return;
      setStatuses(current => check <= lastAutomationAction.current
        ? { ...next, automation: current.automation ?? next.automation }
        : next);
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
    if (unsupported) return;
    if (!checkedOnStartup.current && !enabled) {
      // 启动后静默复检屏幕录制，系统权限页打开后以整页检测为准。
      // 重启复检标记由原生端在用户确认重启后写入，这里只读取；权限页显示结果后再清除。
      const afterRestart = invoke<boolean>('permissions_restart_recheck_pending').catch(() => false);
      void invoke<PermissionStatus>('permission_recheck', { permission: 'screenCapture' })
        .then(async result => {
          setStatuses(current => current.screenCapture === undefined
            ? { ...current, screenCapture: result }
            : current);
          if (await afterRestart) setRestartRecheck(result);
        })
        .catch(async error => {
          if (await afterRestart) {
            setRestartRecheck('unknown');
            // 单独保存，整页检测成功不会清掉这条复检错误。
            setRestartRecheckError(`重启后复检屏幕录制失败：${error}`);
          }
        });
    }
    checkedOnStartup.current = true;
    if (!enabled) return;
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

  // 已开启完全磁盘访问时，文件夹状态以最新整页检测为准，不再显示上次单独检测的结果。
  const usesLastFolderCheck = (permission: Permission): permission is FolderPermission =>
    isFolder(permission) && statuses.fullDiskAccess !== 'granted' && folderChecks[permission] !== undefined;

  const isLastFolderCheck = (permission: Permission) => usesLastFolderCheck(permission);

  const getStatus = (permission: Permission): PermissionStatus => {
    const lastFolderCheck = usesLastFolderCheck(permission) ? folderChecks[permission] : undefined;
    return lastFolderCheck ?? statuses[permission] ?? 'unknown';
  };

  const recordResult = (permission: Permission, result: PermissionStatus) => {
    if (isFolder(permission)) {
      if (result !== 'unknown') setFolderChecks(current => ({ ...current, [permission]: result }));
      return;
    }
    // 保留主动复检结果，避免被更早开始的后台自动化检测覆盖。
    if (permission === 'automation') lastAutomationAction.current = latestCheck.current;
    setStatuses(current => ({ ...current, [permission]: result }));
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

  const recheck = (permission: Permission) => {
    // 已开启完全磁盘访问时文件夹状态跟随整页检测，重新检测也刷新整页。
    if ((isFolder(permission) && statuses.fullDiskAccess !== 'granted') || permission === 'automation') {
      return runAction(permission, '重新检测失败', async () => {
        recordResult(permission, await invoke<PermissionStatus>('permission_recheck', { permission }));
      });
    }
    setActionError(null);
    return refresh();
  };

  const request = (permission: Permission) => runAction(permission, '请求授权失败', async () => {
    const result = await invoke<PermissionStatus>('permission_request', { permission });
    if (isFolder(permission) || permission === 'automation') {
      recordResult(permission, result);
      return;
    }
    if (permission === 'screenCapture') {
      if (result !== 'unknown') recordResult(permission, result);
      setScreenCaptureHint(result === 'granted' ? 'activate' : 'confirm');
    }
    await refresh();
  });

  const openSettings = (permission: Permission) => runAction(permission, '打开系统设置失败', async () => {
    // 打开前已授权时只是查看设置，不提示重启。
    const grantedBefore = permission === 'screenCapture' && getStatus('screenCapture') === 'granted';
    await invoke('permission_open_settings', { permission });
    if (permission === 'screenCapture' && !grantedBefore) setScreenCaptureHint('confirm');
  });

  const screenCaptureGranted = getStatus('screenCapture') === 'granted';
  // 本次授权流程中检测到已授权时，提示重启生效。
  const screenCaptureRestart = screenCaptureGranted
    ? (screenCaptureHint === null ? null : 'activate')
    : (screenCaptureHint === 'activate' ? 'confirm' : screenCaptureHint);

  const confirmScreenCaptureToggle = () => {
    if (screenCaptureRestart === 'confirm') setScreenCaptureHint('recheck');
  };

  const restart = () => {
    if (isChecking || screenCaptureRestart === null || screenCaptureRestart === 'confirm') return;
    return runAction('screenCapture', '重启 Bento 失败', () => invoke<void>('permissions_restart'));
  };

  useEffect(() => {
    if (!enabled || restartRecheck === null) return;
    void invoke<void>('permissions_clear_restart_recheck').catch(() => undefined);
  }, [enabled, restartRecheck]);

  const dismissRestartRecheck = () => {
    setRestartRecheck(null);
    setRestartRecheckError(null);
  };

  return {
    unsupported,
    isReady: statuses.fullDiskAccess !== undefined,
    isChecking,
    isActing,
    checkError,
    actionError,
    screenCaptureRestart,
    confirmScreenCaptureToggle,
    restartRecheck,
    restartRecheckError,
    dismissRestartRecheck,
    getStatus,
    isLastFolderCheck,
    recheck,
    request,
    openSettings,
    restart,
  };
}

export type PermissionsController = ReturnType<typeof usePermissions>;
