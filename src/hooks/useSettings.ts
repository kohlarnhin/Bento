import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { DEFAULT_TERMINAL_FONT_SIZE } from '../lib/terminalAppearance';
import { setTerminalFontSize } from '../lib/terminalRegistry';
import type { WindowSizeState, WindowSizeTier } from '../lib/windowSize';

interface Settings {
  'terminal.fontSize': number;
  'terminal.maxPerProject': number;
  'autostart.defaultApplied': boolean;
  'appearance.theme': Appearance;
  'terminal.quickCommands'?: boolean;
  'terminal.commandNotices': boolean;
  'terminal.agentNotices': boolean;
  'terminal.programNotices': boolean;
  'tray.enabled': boolean;
  'pet.enabled': boolean;
  'pet.top.enabled'?: boolean;
  'pet.corner.enabled'?: boolean;
  /** null until decided once from the saved hosts (see resolveRemoteModule). */
  'remote.enabled'?: boolean | null;
}

const defaults = {
  'terminal.quickCommands': true,
  'terminal.commandNotices': true,
  'terminal.agentNotices': true,
  'terminal.programNotices': true,
  'tray.enabled': true,
  'pet.enabled': true,
  'pet.top.enabled': true,
  'pet.corner.enabled': true,
  'remote.enabled': false,
};
type Feature = keyof typeof defaults;
type Appearance = 'system' | 'light' | 'dark';

interface AutostartStatus {
  available: boolean;
  enabled: boolean;
  reason?: string;
}

// React StrictMode remounts share the initial reads, so terminals are fitted only once.
let initialSettings: Promise<Settings> | undefined;
let initialAutostart: Promise<AutostartStatus> | undefined;

export function useSettings() {
  const [appearance, setAppearance] = useState<Appearance>('system');
  const [appearanceSaving, setAppearanceSaving] = useState(false);
  const [appearanceError, setAppearanceError] = useState<string | null>(null);
  const appearancePending = useRef(false);
  const [systemDark, setSystemDark] = useState(() => window.matchMedia('(prefers-color-scheme: dark)').matches);
  const colorScheme = appearance === 'system' ? (systemDark ? 'dark' : 'light') : appearance;
  useEffect(() => {
    const scheme = window.matchMedia('(prefers-color-scheme: dark)');
    const update = () => setSystemDark(scheme.matches);
    scheme.addEventListener('change', update);
    update();
    return () => scheme.removeEventListener('change', update);
  }, []);
  useLayoutEffect(() => {
    document.documentElement.classList.toggle('dark', colorScheme === 'dark');
  }, [colorScheme]);
  const [fontSize, setFontSize] = useState(DEFAULT_TERMINAL_FONT_SIZE);
  const [fontLoading, setFontLoading] = useState(true);
  const [fontSaving, setFontSaving] = useState(false);
  const [fontError, setFontError] = useState<string | null>(null);
  const [maxPerProject, setMaxPerProject] = useState(2);
  const [maxSaving, setMaxSaving] = useState(false);
  const [maxError, setMaxError] = useState<string | null>(null);
  const [features, setFeatures] = useState(defaults);
  /** The saved 远程主机（SSH） switch; null while never decided, undefined before settings load. */
  const [remoteSaved, setRemoteSaved] = useState<boolean | null | undefined>(undefined);
  const [featureSaving, setFeatureSaving] = useState<Feature>();
  const [featureError, setFeatureError] = useState<{ key: Feature; message: string } | null>(null);
  const featurePending = useRef(false);
  const [autostart, setAutostart] = useState<AutostartStatus | null>(null);
  const [autostartSaving, setAutostartSaving] = useState(false);
  const [autostartError, setAutostartError] = useState<string | null>(null);
  const requestedFontSize = useRef(DEFAULT_TERMINAL_FONT_SIZE);
  const savedFontSize = useRef(DEFAULT_TERMINAL_FONT_SIZE);
  const fontRevision = useRef(0);
  const fontSaveQueue = useRef(Promise.resolve());
  const maxPending = useRef(false);
  const autostartPending = useRef(false);
  const [windowSize, setWindowSize] = useState<WindowSizeState | null>(null);
  const [windowSizeSaving, setWindowSizeSaving] = useState(false);
  const [windowSizeError, setWindowSizeError] = useState<string | null>(null);
  const windowSizePending = useRef(false);

  // Sizes depend on the screen the window is on, so Settings re-reads them when it opens.
  const refreshWindowSize = useCallback(async () => {
    try {
      setWindowSize(await invoke<WindowSizeState>('get_window_size'));
    } catch (error) {
      setWindowSizeError(`读取窗口大小失败：${error}`);
    }
  }, []);

  useEffect(() => {
    void refreshWindowSize();
    // The Window menu and ⌃⌘1-3 switch tiers too; every switch reports the new state here.
    const unlisten = listen<WindowSizeState>('bento-window-size', ({ payload }) => {
      setWindowSize(payload);
      setWindowSizeError(null);
    });
    return () => { void unlisten.then(stop => stop()); };
  }, [refreshWindowSize]);

  /** Resolves to an error message, or null once the window has its new size. */
  const changeWindowSize = useCallback(async (tier: WindowSizeTier): Promise<string | null> => {
    if (windowSizePending.current) return null;
    windowSizePending.current = true;
    setWindowSizeSaving(true);
    setWindowSizeError(null);
    try {
      setWindowSize(await invoke<WindowSizeState>('set_window_size', { tier }));
      return null;
    } catch (error) {
      const message = String(error);
      setWindowSizeError(message);
      return message;
    } finally {
      windowSizePending.current = false;
      setWindowSizeSaving(false);
    }
  }, []);

  useEffect(() => {
    let active = true;
    initialSettings ??= invoke<Settings>('get_settings');
    initialAutostart ??= invoke<AutostartStatus>('autostart_status');
    void initialSettings.then(settings => {
      if (!active) return;
      savedFontSize.current = settings['terminal.fontSize'];
      if (fontRevision.current === 0) {
        requestedFontSize.current = settings['terminal.fontSize'];
        setFontSize(settings['terminal.fontSize']);
        setTerminalFontSize(settings['terminal.fontSize']);
      }
      setMaxPerProject(settings['terminal.maxPerProject']);
      setAppearance(settings['appearance.theme'] ?? 'system');
      setFeatures({
        'terminal.quickCommands': settings['terminal.quickCommands'] ?? defaults['terminal.quickCommands'],
        'terminal.commandNotices': settings['terminal.commandNotices'] ?? true,
        'terminal.agentNotices': settings['terminal.agentNotices'] ?? true,
        'terminal.programNotices': settings['terminal.programNotices'] ?? true,
        'tray.enabled': settings['tray.enabled'] ?? true,
        'pet.enabled': settings['pet.enabled'] ?? true,
        'pet.top.enabled': settings['pet.top.enabled'] ?? true,
        'pet.corner.enabled': settings['pet.corner.enabled'] ?? true,
        'remote.enabled': settings['remote.enabled'] ?? false,
      });
      setRemoteSaved(settings['remote.enabled'] ?? null);
    }).catch(error => { if (active) setFontError(`读取设置失败：${error}`); })
      .finally(() => { if (active) setFontLoading(false); });
    void initialAutostart.then(status => { if (active) setAutostart(status); })
      .catch(error => { if (active) setAutostartError(`读取启动设置失败：${error}`); });
    return () => { active = false; };
  }, []);

  const changeAppearance = async (next: Appearance) => {
    if (appearancePending.current || next === appearance) return;
    appearancePending.current = true;
    setAppearanceSaving(true);
    setAppearanceError(null);
    setAppearance(next);
    try {
      await invoke('set_setting', { key: 'appearance.theme', value: next });
    } catch (error) {
      setAppearance(appearance);
      setAppearanceError(`保存外观失败：${error}`);
    } finally {
      appearancePending.current = false;
      setAppearanceSaving(false);
    }
  };

  const changeFontSize = useCallback((next: number | ((current: number) => number)) => {
    const size = typeof next === 'function' ? next(requestedFontSize.current) : next;
    if (!Number.isInteger(size) || size < 12 || size > 20 || size === requestedFontSize.current) return Promise.resolve();
    const revision = ++fontRevision.current;
    requestedFontSize.current = size;
    setFontSaving(true);
    setFontError(null);
    setFontSize(size);
    setTerminalFontSize(size);
    // Keep the display immediate and serialize writes, including rapid zooms.
    fontSaveQueue.current = fontSaveQueue.current.then(async () => {
      try {
        await initialSettings?.catch(() => undefined);
        await invoke('set_setting', { key: 'terminal.fontSize', value: size });
        savedFontSize.current = size;
      } catch (error) {
        if (revision === fontRevision.current) {
          requestedFontSize.current = savedFontSize.current;
          setFontSize(savedFontSize.current);
          setTerminalFontSize(savedFontSize.current);
          setFontError(`保存字号失败：${error}`);
        }
      } finally {
        if (revision === fontRevision.current) setFontSaving(false);
      }
    });
    return fontSaveQueue.current;
  }, []);

  const changeMaxPerProject = useCallback(async (max: number) => {
    if (maxPending.current || !Number.isInteger(max) || max < 1 || max > 6) return;
    maxPending.current = true;
    const previous = maxPerProject;
    setMaxSaving(true);
    setMaxError(null);
    setMaxPerProject(max);
    try {
      await invoke('set_setting', { key: 'terminal.maxPerProject', value: max });
    } catch (error) {
      setMaxPerProject(previous);
      setMaxError(`保存终端数量失败：${error}`);
    } finally {
      maxPending.current = false;
      setMaxSaving(false);
    }
  }, [maxPerProject]);

  const changeAutostart = useCallback(async (enabled: boolean) => {
    if (!autostart?.available || autostartPending.current) return;
    autostartPending.current = true;
    const previous = autostart;
    setAutostartSaving(true);
    setAutostartError(null);
    setAutostart({ ...previous, enabled });
    try {
      setAutostart(await invoke<AutostartStatus>('set_autostart', { enabled }));
    } catch (error) {
      setAutostart(previous);
      setAutostartError(`更改启动设置失败：${error}`);
    } finally {
      autostartPending.current = false;
      setAutostartSaving(false);
    }
  }, [autostart]);

  const changeFeature = useCallback(async (key: Feature, value: boolean) => {
    if (featurePending.current) return;
    featurePending.current = true;
    setFeatureSaving(key);
    setFeatureError(null);
    try {
      await invoke('set_setting', { key, value });
      setFeatures(previous => ({ ...previous, [key]: value }));
      if (key === 'remote.enabled') setRemoteSaved(value);
    } catch (error) {
      setFeatureError({ key, message: String(error) });
    } finally {
      featurePending.current = false;
      setFeatureSaving(undefined);
    }
  }, []);

  return { fontSize, fontLoading, fontSaving, fontError, changeFontSize,
    maxPerProject, maxSaving, maxError, changeMaxPerProject,
    features, featureSaving, featureError, changeFeature, remoteSaved,
    appearance, colorScheme, appearanceSaving, appearanceError, changeAppearance,
    autostart, autostartSaving, autostartError, changeAutostart,
    windowSize, windowSizeSaving, windowSizeError, changeWindowSize, refreshWindowSize };
}

export type SettingsController = ReturnType<typeof useSettings>;
