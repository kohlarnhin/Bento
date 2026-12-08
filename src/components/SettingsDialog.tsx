import { useEffect, useState, type KeyboardEvent, type ReactNode } from 'react';
import { Bell, Check, Info, PawPrint, ShieldCheck, SlidersHorizontal, SquareTerminal } from 'lucide-react';
import { PET_LOOK, PET_PASTIMES, readPastimesOff, writePastimesOff } from '../lib/petPastimes';
import type { SettingsController } from '../hooks/useSettings';
import type { UpdaterController } from '../hooks/useUpdater';
import type { Permission, PermissionsController, PermissionStatus } from '../hooks/usePermissions';
import { DEFAULT_TERMINAL_FONT_SIZE } from '../lib/terminalAppearance';
import { WINDOW_SIZE_TIERS, describeWindowSizeTier } from '../lib/windowSize';
import { Badge } from './ui/badge';
import Button from './ui/button';
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from './ui/dialog';
import { Select } from './ui/select';
import { SegmentedControl } from './ui/segmented-control';
import { Switch } from './ui/switch';

const categories = [
  { id: 'general', label: '通用', icon: SlidersHorizontal },
  { id: 'terminal', label: '终端', icon: SquareTerminal },
  { id: 'notifications', label: '通知', icon: Bell },
  { id: 'pet', label: '桌宠', icon: PawPrint },
  { id: 'permissions', label: '系统权限', icon: ShieldCheck },
  { id: 'about', label: '关于', icon: Info },
] as const;

export type SettingsCategory = typeof categories[number]['id'];

const fontSizes = Array.from({ length: 9 }, (_, index) => ({ value: String(index + 12), label: `${index + 12} px` }));
const terminalLimits = Array.from({ length: 6 }, (_, index) => ({ value: String(index + 1), label: `${index + 1} 个` }));
const appearances = [
  { value: 'system', label: '跟随系统' },
  { value: 'light', label: '浅色' },
  { value: 'dark', label: '深色' },
] as const;

function SettingsGroup({ id, title, children }: { id: string; title: string; children: ReactNode }) {
  return <section className="h1-form-section" aria-labelledby={id}>
    <h3 id={id} className="h1-group-title">{title}</h3>
    <div className="settings-group">{children}</div>
  </section>;
}

function SettingsRow({ label, description, error, children }: {
  label: ReactNode;
  description?: ReactNode;
  error?: ReactNode;
  children: ReactNode;
}) {
  return <div className="settings-row">
    <div className="h1-list-row max-[480px]:flex-wrap max-[480px]:gap-2">
      <div className="min-w-0">
        <div className="text-[13.5px] leading-[18px]">{label}</div>
        {description && <div className="mt-1 space-y-1 text-xs leading-4 text-muted-foreground">{description}</div>}
      </div>
      {children}
    </div>
    {error}
  </div>;
}

function FeatureRow({ settings, feature, id = feature, label, description, disabled = false }: {
  settings: SettingsController;
  feature: keyof SettingsController['features'];
  id?: string;
  label: string;
  description?: string;
  disabled?: boolean;
}) {
  const descriptionId = description ? `${id}-help` : undefined;
  const error = settings.featureError?.key === feature ? settings.featureError.message : null;
  return <SettingsRow label={<label htmlFor={id}>{label}</label>}
    description={description && <p id={descriptionId}>{description}</p>}
    error={error && <p role="alert" className="h1-list-note">{error}</p>}>
    <Switch id={id} checked={settings.features[feature]} disabled={disabled || settings.fontLoading || !!settings.featureSaving}
      aria-describedby={descriptionId} onCheckedChange={value => { void settings.changeFeature(feature, value); }} />
  </SettingsRow>;
}

function WindowSizeRow({ settings }: { settings: SettingsController }) {
  const { refreshWindowSize, windowSize } = settings;
  useEffect(() => { void refreshWindowSize(); }, [refreshWindowSize]);
  const info = (tier: string) => windowSize?.tiers.find(item => item.tier === tier);
  const options = WINDOW_SIZE_TIERS.map(({ value, label, shortcut }) => {
    const detail = describeWindowSizeTier(info(value));
    return { value, label, title: detail ? `${detail}（${shortcut}）` : shortcut };
  });
  const sizes = windowSize?.tiers.filter(item => item.available).map(item => `${item.label} ${item.width}×${item.height}`).join(' · ');
  return <SettingsRow label={<span id="settings-window-size">窗口大小</span>}
    description={<>
      <p id="settings-window-size-help">{sizes ? `当前屏幕：${sizes}` : '按当前屏幕计算'}</p>
      <p>「最大」不超过屏幕面积的 80%。也可用「窗口」菜单或 ⌃⌘1 / 2 / 3 切换</p>
    </>}
    error={settings.windowSizeError && <p role="alert" className="h1-list-note" data-window-size-error>{settings.windowSizeError}</p>}>
    <SegmentedControl labelledBy="settings-window-size" value={windowSize?.tier ?? 'standard'} options={options}
      disabled={!windowSize || settings.windowSizeSaving}
      className="max-w-full shrink-0 [&>button]:flex-none [&>button]:whitespace-nowrap [&>button]:px-3"
      onChange={value => { void settings.changeWindowSize(value); }} />
  </SettingsRow>;
}

function GeneralSettings({ settings }: { settings: SettingsController }) {
  const autostartReason = settings.autostart?.reason;
  return <>
    <SettingsGroup id="settings-appearance-group" title="外观">
      <SettingsRow label={<span id="settings-appearance">主题</span>}
        error={settings.appearanceError && <p role="alert" className="h1-list-note">{settings.appearanceError}</p>}>
        <SegmentedControl labelledBy="settings-appearance" value={settings.appearance} options={appearances}
          disabled={settings.fontLoading || settings.appearanceSaving}
          className="max-w-full shrink-0 [&>button]:flex-none [&>button]:whitespace-nowrap [&>button]:px-3"
          onChange={value => { void settings.changeAppearance(value); }} />
      </SettingsRow>
      <WindowSizeRow settings={settings} />
    </SettingsGroup>

    <SettingsGroup id="settings-startup-group" title="启动">
      <SettingsRow label={<label htmlFor="settings-autostart">登录时启动 Bento</label>}
        description={<>
          <p id="settings-autostart-help">登录 macOS 后在菜单栏中静默运行，不打开窗口</p>
          {autostartReason && <p id="settings-autostart-reason">{autostartReason}</p>}
        </>}
        error={settings.autostartError && <p role="alert" className="h1-list-note" data-autostart-error>{settings.autostartError}</p>}>
        <Switch id="settings-autostart" checked={settings.autostart?.enabled ?? false}
          disabled={!settings.autostart?.available || settings.autostartSaving}
          aria-describedby={autostartReason ? 'settings-autostart-help settings-autostart-reason' : 'settings-autostart-help'}
          onCheckedChange={enabled => { void settings.changeAutostart(enabled); }} />
      </SettingsRow>
      <FeatureRow settings={settings} feature="tray.enabled" id="settings-show-tray" label="在菜单栏显示" />
    </SettingsGroup>

    <SettingsGroup id="settings-modules-group" title="功能">
      <FeatureRow settings={settings} feature="remote.enabled" id="settings-remote-hosts" label="远程主机（SSH）"
        description="在侧栏显示「项目 | 主机」切换，用 SSH 打开服务器终端、管理文件。关闭只是隐藏，主机、钥匙串里的密码和已打开的终端都会保留" />
    </SettingsGroup>
  </>;
}

function PetSettings({ settings }: { settings: SettingsController }) {
  const [off, setOff] = useState(readPastimesOff);
  const petOn = settings.features['pet.enabled'];
  const onCount = PET_PASTIMES.filter(item => !off.includes(item.id)).length;
  const toggle = (id: string) => {
    const turningOff = !off.includes(id);
    // At least one pastime stays in the round.
    if (turningOff && onCount <= 1) return;
    const next = turningOff ? [...off, id] : off.filter(item => item !== id);
    setOff(next);
    writePastimesOff(next);
  };
  return <>
    <SettingsGroup id="settings-pet-look-group" title="当前形象">
      <SettingsRow label={PET_LOOK.name} description={<p>{PET_LOOK.description}</p>}>
        <img src={PET_LOOK.src} alt={`${PET_LOOK.name} 当前形象`} draggable={false} className="h-20 w-auto shrink-0 object-contain" />
      </SettingsRow>
    </SettingsGroup>

    <SettingsGroup id="settings-pet-show-group" title="显示">
      <FeatureRow settings={settings} feature="pet.enabled" id="settings-show-pet" label="桌宠"
        description="Bento 在前台时站在窗口上，切到别的 App 时去屏幕右下角，右键可快速启停项目" />
      <FeatureRow settings={settings} feature="pet.top.enabled" id="settings-show-pet-top" label="在窗口顶部显示"
        description="Bento 在前台时，在窗口顶边上走来走去" disabled={!petOn} />
      <FeatureRow settings={settings} feature="pet.corner.enabled" id="settings-show-pet-corner" label="在屏幕右下角显示"
        description="切到别的 App 时在右下角展示动作；把文件夹拖给它可以添加项目" disabled={!petOn} />
    </SettingsGroup>

    <SettingsGroup id="settings-pet-pastimes-group" title="右下角动作">
      <div className="settings-row">
        <p className="px-3 pt-3 text-xs leading-4 text-muted-foreground">勾选的动作参与循环：每轮随机展示一遍、不重复，播完再重新随机。至少保留一个。</p>
        <div role="group" aria-label="参与循环的动作" className="grid grid-cols-[repeat(auto-fill,minmax(92px,1fr))] gap-2 p-3">
          {PET_PASTIMES.map(item => {
            const on = !off.includes(item.id);
            return <button key={item.id} type="button" aria-pressed={on} disabled={on && onCount <= 1}
              title={on && onCount <= 1 ? '至少保留一个动作' : on ? '点击移出循环' : '点击加入循环'}
              onClick={() => toggle(item.id)}
              className={`relative flex flex-col items-center gap-1 rounded-[10px] border px-1.5 pb-2 pt-1.5 text-[12px] transition-colors disabled:cursor-not-allowed ${on ? 'border-primary/60 bg-primary/5 text-foreground' : 'border-border text-muted-foreground opacity-60 hover:opacity-90'}`}>
              <img src={item.thumb} alt="" draggable={false} loading="lazy" className="h-16 w-full object-contain" />
              <span>{item.label}{item.note && <span className="ml-0.5 text-[10px] text-muted-foreground">（{item.note}）</span>}</span>
              <span aria-hidden="true" className={`absolute right-1.5 top-1.5 flex size-4 items-center justify-center rounded-full border ${on ? 'border-primary bg-primary text-primary-foreground' : 'border-border bg-background'}`}>
                {on && <Check size={11} strokeWidth={3} />}
              </span>
            </button>;
          })}
        </div>
      </div>
    </SettingsGroup>
  </>;
}

function TerminalSettings({ settings }: { settings: SettingsController }) {
  return <>
    <SettingsGroup id="settings-display-group" title="显示">
      <SettingsRow label={<label htmlFor="settings-font-size">字号</label>}
        description={<p id="settings-font-help">立即应用到所有终端，默认 {DEFAULT_TERMINAL_FONT_SIZE} px</p>}
        error={settings.fontError && <p role="alert" className="h1-list-note" data-font-size-error>{settings.fontError}</p>}>
        <Select id="settings-font-size" label="字号" value={String(settings.fontSize)} options={fontSizes} clearRowsWhenAbove
          disabled={settings.fontLoading || settings.fontSaving} aria-describedby="settings-font-help" data-settings-font-size
          onValueChange={value => { void settings.changeFontSize(Number(value)); }} className="w-24 shrink-0 tabular-nums" />
      </SettingsRow>
      <SettingsRow label={<label htmlFor="settings-max-terminals">每个项目最多终端数</label>}
        description={<p id="settings-max-terminals-help">调低不会关闭已打开的终端</p>}
        error={settings.maxError && <p role="alert" className="h1-list-note" data-max-terminals-error>{settings.maxError}</p>}>
        <Select id="settings-max-terminals" label="每个项目最多终端数" value={String(settings.maxPerProject)} options={terminalLimits} clearRowsWhenAbove
          disabled={settings.fontLoading || settings.maxSaving} aria-describedby="settings-max-terminals-help" data-settings-max-terminals
          onValueChange={value => { void settings.changeMaxPerProject(Number(value)); }} className="w-24 shrink-0 tabular-nums" />
      </SettingsRow>
    </SettingsGroup>

    <SettingsGroup id="settings-terminal-features-group" title="功能">
      <FeatureRow settings={settings} feature="terminal.quickCommands" label="常用命令"
        description="终端底部的命令栏。关闭后不再显示，已保存的命令会保留" />
    </SettingsGroup>
  </>;
}

const permissionRows: { id: Permission; label: string; description: string; note?: string }[] = [
  { id: 'fullDiskAccess', label: '完全磁盘访问', description: '访问 macOS 保护的文件和应用数据，包含下列三个文件夹。', note: '推荐' },
  { id: 'desktop', label: '桌面', description: '访问桌面文件夹。' },
  { id: 'documents', label: '文稿', description: '访问文稿文件夹。' },
  { id: 'downloads', label: '下载', description: '访问下载文件夹。' },
  { id: 'screenCapture', label: '屏幕录制', description: '截取或录制屏幕画面。', note: '可选' },
  { id: 'accessibility', label: '辅助功能', description: '读取并操作其他应用的界面。', note: '可选' },
  { id: 'automation', label: '自动化', description: '通过 Apple 事件控制其他应用，此处检测 System Events 的授权。', note: '可选' },
];

const permissionStatuses: Record<PermissionStatus, string> = {
  granted: '已授权',
  denied: '未授权',
  unknown: '待检测',
  unavailable: '无法检测',
};

export function PermissionsSettings({ permissions }: { permissions: PermissionsController }) {
  const actionsDisabled = !permissions.isReady || permissions.isActing;
  return <>
    <p className="text-[13px] leading-5 text-muted-foreground">在 Bento 中启动的项目、终端以及终端里运行的 Claude Code / Codex 等命令，会继承 Bento 的系统权限。</p>
    {permissions.unsupported ? <p className="text-[13px] text-muted-foreground">系统权限管理仅在 macOS 应用中可用。</p> : <>
      <p className="text-xs leading-4 text-muted-foreground">重新检测桌面、文稿或下载文件夹时，macOS 可能弹出授权提示。</p>
      {permissions.checkError && <p role="alert" className="break-words text-xs text-destructive">{permissions.checkError}</p>}
      {permissions.restartRecheck !== null && <div role="status" className="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
        {permissions.restartRecheckError
          ? <span role="alert" className="break-words text-destructive">{permissions.restartRecheckError}</span>
          : <span>重启后复检：屏幕录制{permissionStatuses[permissions.restartRecheck]}{permissions.restartRecheck === 'granted' ? '' : '，请在系统设置中确认已为 Bento 开启。'}</span>}
        <Button type="button" variant="link" size="sm" onClick={permissions.dismissRestartRecheck}>知道了</Button>
      </div>}
      <div className="settings-group" aria-busy={permissions.isChecking || permissions.isActing}>
        {permissionRows.map(({ id, label, description, note }) => {
          const status = permissions.getStatus(id);
          const canRequest = id !== 'fullDiskAccess' && status !== 'granted';
          const screenCaptureRestart = id === 'screenCapture' ? permissions.screenCaptureRestart : null;
          return <SettingsRow key={id} label={<div className="flex flex-wrap items-center gap-x-2 gap-y-1">
            <span>{label}</span>
            {note && <Badge variant="outline">{note}</Badge>}
            <span className="inline-flex items-center gap-1.5 whitespace-nowrap text-[11px] text-muted-foreground">
              <span aria-hidden="true" className="h1-status-dot" data-tone={status === 'granted' ? 'running' : undefined} />
              {permissions.isLastFolderCheck(id) ? `上次检测 · ${permissionStatuses[status]}` : permissionStatuses[status]}
            </span>
          </div>} description={<>
            <p>{description}</p>
            {screenCaptureRestart === 'confirm' && <div className="flex flex-wrap items-center gap-2 pt-1">
              <span>请确认已在系统设置中为 Bento 开启屏幕录制。</span>
              <Button type="button" variant="outline" size="sm" disabled={actionsDisabled || permissions.isChecking}
                onClick={permissions.confirmScreenCaptureToggle}>我已开启</Button>
            </div>}
            {(screenCaptureRestart === 'activate' || screenCaptureRestart === 'recheck') &&
              <Button type="button" variant="outline" size="sm" disabled={actionsDisabled || permissions.isChecking}
                onClick={() => void permissions.restart()}>{screenCaptureRestart === 'activate' ? '重启 Bento 生效' : '重启并复检'}</Button>}
          </>} error={permissions.actionError?.permission === id && <p role="alert" className="h1-list-note">{permissions.actionError.message}</p>}>
            <div className="ml-auto flex shrink-0 items-center justify-end gap-1.5 max-[480px]:max-w-full max-[480px]:flex-wrap">
              {canRequest && <Button type="button" variant="outline" size="sm" disabled={actionsDisabled}
                aria-label={`请求授权（${label}）`} onClick={() => void permissions.request(id)}>请求授权</Button>}
              <Button type="button" variant="outline" size="sm" disabled={actionsDisabled}
                aria-label={`打开系统设置（${label}）`} onClick={() => void permissions.openSettings(id)}>打开系统设置</Button>
              <Button type="button" variant="link" size="sm" disabled={permissions.isChecking || permissions.isActing}
                aria-label={`重新检测（${label}）`} onClick={() => void permissions.recheck(id)}>重新检测</Button>
            </div>
          </SettingsRow>;
        })}
      </div>
    </>}
  </>;
}

export function SettingsDialog({ settings, updater, permissions, category, onCategoryChange, onClose, onCheckUpdates }: {
  settings: SettingsController;
  updater: UpdaterController;
  permissions: PermissionsController;
  category: SettingsCategory;
  onCategoryChange: (category: SettingsCategory) => void;
  onClose: () => void;
  onCheckUpdates: () => void;
}) {
  const activeIndex = categories.findIndex(item => item.id === category);
  const version = updater.currentVersion || '…';
  const panels: Record<SettingsCategory, ReactNode> = {
    general: <GeneralSettings settings={settings} />,
    terminal: <TerminalSettings settings={settings} />,
    notifications: <SettingsGroup id="settings-notification-group" title="通知">
      <FeatureRow settings={settings} feature="terminal.commandNotices" label="命令完成通知" description="较长的命令跑完时提醒你" />
      <FeatureRow settings={settings} feature="terminal.agentNotices" label="AI 会话提醒" description="Codex 等 AI CLI 等你确认或一轮结束时提醒你" />
      <FeatureRow settings={settings} feature="terminal.programNotices" label="终端程序通知" description="终端里的其他程序发出系统通知时（OSC 9 / 777），在 Bento 后台转为通知" />
    </SettingsGroup>,
    pet: <PetSettings settings={settings} />,
    permissions: <PermissionsSettings permissions={permissions} />,
    about: <div className="settings-group">
      <SettingsRow label={<>版本 <span className="tabular-nums">v{version}</span></>}>
        <Button variant="outline" size="sm" className="shrink-0" onClick={onCheckUpdates}>检查更新</Button>
      </SettingsRow>
    </div>,
  };

  const onCategoryKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const count = categories.length;
    let next: number;
    switch (event.key) {
      case 'ArrowUp': next = (activeIndex - 1 + count) % count; break;
      case 'ArrowDown': next = (activeIndex + 1) % count; break;
      case 'Home': next = 0; break;
      case 'End': next = count - 1; break;
      default: return;
    }
    event.preventDefault();
    onCategoryChange(categories[next].id);
    event.currentTarget.querySelectorAll<HTMLButtonElement>('[role="tab"]')[next]?.focus();
  };

  return <Dialog open onOpenChange={open => { if (!open) onClose(); }}>
    <DialogContent className="h-[560px] max-h-[90dvh] w-[90vw] max-w-[780px] grid-cols-[clamp(112px,24.4%,190px)_minmax(0,1fr)] gap-0 rounded-2xl p-0"
      closeClassName="right-5 top-5" data-settings-dialog>
      <aside className="settings-sidebar flex min-h-0 flex-col overflow-y-auto rounded-l-[15px] px-3 py-5">
        <p className="mb-5 px-2.5 text-[15px] font-semibold">设置</p>
        <div role="tablist" aria-label="设置分类" aria-orientation="vertical" className="grid gap-1" onKeyDown={onCategoryKeyDown}>
          {categories.map(({ id, label, icon: Icon }) => <button key={id} type="button" role="tab"
            id={`settings-tab-${id}`} aria-controls={`settings-panel-${id}`} aria-selected={category === id}
            tabIndex={category === id ? 0 : -1} onClick={event => {
              event.currentTarget.focus();
              onCategoryChange(id);
            }}
            className="settings-tab flex h-9 w-full items-center gap-2.5 rounded-[8px] px-2.5 text-left text-[13px] text-muted-foreground hover:text-foreground aria-selected:font-semibold aria-selected:text-foreground">
            <Icon size={15} className="shrink-0" aria-hidden="true" />
            {label}
          </button>)}
        </div>
        <p className="mt-auto px-2.5 pt-5 text-[11px] tabular-nums text-muted-foreground">Bento v{version}</p>
      </aside>

      <div className="flex min-h-0 min-w-0 flex-col">
        <DialogHeader className="shrink-0 pb-5 pl-[clamp(12px,3vw,30px)] pr-14 pt-6">
          <DialogTitle className="text-[23px] leading-8"><span className="sr-only">设置 · </span>{categories[activeIndex].label}</DialogTitle>
          <DialogDescription className="sr-only">管理外观、窗口大小、启动、终端、通知、桌宠、系统权限和更新设置。</DialogDescription>
        </DialogHeader>
        {categories.map(({ id }) => <div key={id} id={`settings-panel-${id}`} role="tabpanel"
          aria-labelledby={`settings-tab-${id}`} hidden={category !== id} tabIndex={category === id ? 0 : undefined}
          className="min-h-0 flex-1 space-y-[18px] overflow-y-auto overscroll-contain px-[clamp(12px,3vw,30px)] pb-6">
          {category === id && panels[id]}
        </div>)}
      </div>
    </DialogContent>
  </Dialog>;
}
