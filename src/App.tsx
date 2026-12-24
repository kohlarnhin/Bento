import { useEffect, useLayoutEffect, useState, useCallback, useRef, useMemo, useSyncExternalStore, type CSSProperties } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { emitTo, listen } from '@tauri-apps/api/event';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { getCurrentWindow } from '@tauri-apps/api/window';
import type { DragDropEvent } from '@tauri-apps/api/webview';
import { FolderPlus, Server } from 'lucide-react';
import { toast } from 'sonner';
import { TooltipProvider } from './components/ui/tooltip';
import { ProjectCard } from './components/ProjectCard';
import { TerminalLogsModal } from './components/TerminalLogs';
import { ProjectSidebar } from './components/ProjectSidebar';
import { ProjectFocusRail } from './components/ProjectFocusRail';
import type { TerminalWorkspaceControls } from './components/TerminalWorkspace';
import { ProjectFormDialog } from './components/ProjectFormDialog';
import { ProjectDeleteDialog } from './components/ProjectDeleteDialog';
import { ExternalProcessDialog } from './components/ExternalProcessDialog';
import { StopAllProjectsDialog } from './components/StopAllProjectsDialog';
import { UpdateDialog } from './components/UpdateDialog';
import { useUpdater } from './hooks/useUpdater';
import { useSettings } from './hooks/useSettings';
import { usePermissions } from './hooks/usePermissions';
import { useWindowMotion } from './hooks/useWindowMotion';
import { useButtonPressMotion } from './hooks/useButtonPressMotion';
import { SettingsDialog, type SettingsCategory } from './components/SettingsDialog';
import { QuickSwitcher } from './components/QuickSwitcher';
import { GroupDialog } from './components/GroupDialog';
import { RemoteHostView, type RemoteView } from './components/RemoteHostView';
import { RemoteHostDeleteDialog, RemoteHostDialog, RemoteImportDialog } from './components/RemoteHostDialogs';
import type { RemoteHostAction } from './components/ProjectSidebar';
import { importSummary, isRemoteTerminal, REMOTE_TERMINAL_PREFIX, remoteTerminalId } from './lib/remoteHosts';
import { activeHostIds, effectiveSpace, emptySpaceMemory, hostHeadings, hostNavigation, HOST_FILTER_KEY, loadSidebarState, PINNED_HOSTS_KEY,
  resolveRemoteModule, savedIdSet, SIDEBAR_SPACE_KEY, SPACE_SHORTCUT_LABEL, toggled, withSearch, type HostFilter, type SidebarSpace, type SpaceMemory } from './lib/sidebarSpaces';
import { getFilesConnected, setFilesConnected, subscribeFilesConnected } from './lib/remoteSessions';
import { dropPoint } from './lib/dropPosition';
import { activeEditor, closeHostDocs, renameHostDocs } from './lib/remoteEditors';
import Button from './components/ui/button';
import { Toaster } from './components/ui/sonner';
import { MotionPresence } from './components/ui/motion-presence';
import { Empty, EmptyTitle, EmptyDescription } from './components/ui/empty';
import { createTerminal, getProjectTerminalSlots, getTerminal, getTerminalSnapshot, initTerminalRegistry, prepareTerminalInput, registerTerminalResult, subscribeTerminals, terminalKey } from './lib/terminalRegistry';
import { activateAgentTerminal, loadAgentIndex, type AgentArgv, type ProjectAgentSession } from './lib/agentSessions';
import { projectLogs } from './lib/useProjectLogs';
import { recordRender } from './lib/renderMetrics';
import { DEFAULT_TERMINAL_FONT_SIZE, TERMINAL_THEME } from './lib/terminalAppearance';
import { windowSizeShortcut } from './lib/windowSize';
import { agentNeedsAttention, agentsByProject, clampTerminalFontSize, firstOpenedTerminalSlot, nextAttentionTarget, terminalSelectionAfterClose } from './lib/terminalUsability';
import { filterSidebarProjects, sidebarNavigation, SIDEBAR_FILTER_KEY, type SidebarFilter } from './lib/sidebarModel';
import { useProjectGitInfos } from './lib/useGitInfo';
import { sameServiceStatuses } from './lib/projectServices';
import {
  ProjectConfig,
  ProjectGroup,
  PortConflict,
  ProjectsResponse,
  ProjectStatus,
  ProjectRuntimeStatus,
  ProjectSelection,
  ProjectDirInspection,
  PortOwner,
  DashboardConflict,
  TerminalCompletion,
  Snippet,
  SnippetChange,
  SshHost,
  SshImportSource,
} from './types';
import './components/terminal.css';

let sidebarDropContext: {
  isDialogOpen: () => boolean;
  openCreate: (inspection: ProjectDirInspection) => void;
  showHover: (name: string | null) => void;
} | undefined;
let sidebarDragPaths: string[] = [];
let sidebarDropPending = false;
const noSnippets: Snippet[] = [];
const noProjectSnippets: Record<string, Snippet[]> = {};
const noHosts: SshHost[] = [];

const HOST_VIEWS_KEY = 'bento.remote.hostViews';
/** The view each host was last left on (files or terminal), kept across launches. */
function loadHostViews(): Record<string, RemoteView> {
  try {
    const saved: unknown = JSON.parse(localStorage.getItem(HOST_VIEWS_KEY) ?? '{}');
    if (!saved || typeof saved !== 'object') return {};
    return Object.fromEntries(Object.entries(saved).filter(([, view]) => view === 'files' || view === 'terminal')) as Record<string, RemoteView>;
  } catch { return {}; }
}

export async function handleSidebarDragDrop(event: DragDropEvent) {
  const sidebar = document.querySelector<HTMLElement>('aside.app-sidebar');
  if (!sidebar || sidebar.inert) return;
  const context = sidebarDropContext;
  if (event.type === 'enter') sidebarDragPaths = event.paths;
  if (!context || context.isDialogOpen() || event.type === 'leave') {
    context?.showHover(null);
    sidebarDragPaths = [];
    return;
  }
  const rect = sidebar.getBoundingClientRect();
  const { x, y } = dropPoint(event.position);
  if (x < rect.left || x >= rect.right || y < rect.top || y >= rect.bottom) {
    context.showHover(null);
    if (event.type === 'drop') sidebarDragPaths = [];
    return;
  }
  if (event.type === 'drop' && !event.paths.length) { context.showHover(null); sidebarDragPaths = []; return; }
  const paths = event.type === 'drop' ? event.paths : sidebarDragPaths;
  const name = paths[0]?.split(/[/\\]/u).filter(Boolean).at(-1) || '项目文件夹';
  if (event.type === 'enter' || event.type === 'over') context.showHover(name);
  else if (event.type === 'drop' && event.paths[0]) {
    context.showHover(null);
    sidebarDragPaths = [];
    if (sidebarDropPending) return;
    sidebarDropPending = true;
    try {
      if (paths.length > 1) toast.info(`一次仅处理首项，已选择「${name}」（共 ${paths.length} 项）`);
      const inspection = await invoke<ProjectDirInspection>('inspect_project_dir', { path: event.paths[0], excludeId: null });
      if (context !== sidebarDropContext || context.isDialogOpen()) return;
      if (!inspection.exists) toast.error(`「${name}」路径不存在，请重新拖入项目文件夹`);
      else if (!inspection.isDir) toast.error(`「${name}」不是文件夹，请拖入项目文件夹`);
      else if (inspection.existingProject) toast.info(`此文件夹已添加为项目「${inspection.existingProject.name}」，请在侧边栏打开`);
      else context.openCreate(inspection);
    } catch (error) {
      toast.error(`检查项目目录失败：${error}`);
    } finally { sidebarDropPending = false; }
  }
}

interface LogPayload {
  projectId: string;
  text: string;
  stream: 'stdout' | 'stderr' | 'system';
}

interface LogBatchPayload {
  projectId: string;
  entries: Pick<LogPayload, 'text' | 'stream'>[];
}

type StatusPayload = ProjectRuntimeStatus;

export function App() {
  recordRender('app');
  const updater = useUpdater();
  const settings = useSettings();
  const terminalControls = useRef<TerminalWorkspaceControls>(null);
  const closeActiveTab = useRef<() => void>(null);
  const [focusMode, setFocusMode] = useState(false);
  const [folderDropName, setFolderDropName] = useState<string | null>(null);
  const toggleFocusMode = useCallback(() => {
    setFocusMode(value => !value);
    setFolderDropName(null);
    terminalControls.current?.focusInput();
  }, []);
  const toggleSplit = useCallback(() => terminalControls.current?.toggleSplit(), []);
  const changeFontSize = settings.changeFontSize;
  const changeWindowSize = settings.changeWindowSize;
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [settingsCategory, setSettingsCategory] = useState<SettingsCategory>('general');
  const permissions = usePermissions(settingsOpen && settingsCategory === 'permissions' && !updater.isModalOpen);
  const terminals = useSyncExternalStore(subscribeTerminals, getTerminalSnapshot);
  const terminalCount = Object.values(terminals).filter(terminal => terminal.alive).length;
  // Remote hosts: the main panel shows a host instead of a project while `remote` is set.
  const [hosts, setHosts] = useState<SshHost[]>([]);
  const [remote, setRemote] = useState<{ hostId: string; view: RemoteView } | null>(null);
  const [remoteSlots, setRemoteSlots] = useState<Record<string, number>>({});
  const [hostForm, setHostForm] = useState<{ host?: SshHost } | null>(null);
  const [importOpen, setImportOpen] = useState<SshImportSource | null>(null);
  const [deleteHost, setDeleteHost] = useState<SshHost | null>(null);
  const remoteHost = remote ? hosts.find(host => host.id === remote.hostId) : undefined;
  const remoteHostSlots = remoteHost ? getProjectTerminalSlots(remoteTerminalId(remoteHost.id), terminals) : [];
  const remoteSlot = remoteHost ? (remoteHostSlots.includes(remoteSlots[remoteHost.id]) ? remoteSlots[remoteHost.id] : remoteHostSlots[0]) : undefined;
  const [hostsLoaded, setHostsLoaded] = useState(false);
  const loadHosts = useCallback(async () => {
    try { setHosts(await invoke<SshHost[]>('remote_hosts_list')); setHostsLoaded(true); }
    catch (error) { toast.error(`读取远程主机失败：${error}`); }
  }, []);
  // 远程主机（SSH） module: decided once from the saved hosts when unset, then only the user changes it.
  const remoteDecision = settings.fontLoading ? null : resolveRemoteModule(settings.remoteSaved, hostsLoaded ? hosts.length : null);
  const remoteEnabled = remoteDecision?.enabled ?? false;
  const remoteDefaultSaved = useRef(false);
  const { changeFeature } = settings;
  useEffect(() => {
    if (!remoteDecision?.persist || remoteDefaultSaved.current) return;
    remoteDefaultSaved.current = true;
    void changeFeature('remote.enabled', remoteDecision.enabled);
  }, [remoteDecision?.persist, remoteDecision?.enabled, changeFeature]);
  const filesConnected = useSyncExternalStore(subscribeFilesConnected, getFilesConnected);
  const activeHosts = useMemo(() => activeHostIds(hosts,
    Object.values(terminals).filter(terminal => terminal.alive && isRemoteTerminal(terminal.projectId)).map(terminal => terminal.projectId.slice(REMOTE_TERMINAL_PREFIX.length)),
    filesConnected), [hosts, terminals, filesConnected]);
  useEffect(() => { void loadHosts(); }, [loadHosts]);
  const [projects, setProjects] = useState<ProjectConfig[]>([]);
  const [groups, setGroups] = useState<ProjectGroup[]>([]);
  const [snippets, setSnippets] = useState<Record<string, Snippet[]>>({});
  const showQuickCommands = !settings.fontLoading && settings.features['terminal.quickCommands'];
  const visibleSnippets = showQuickCommands ? snippets : noProjectSnippets;
  // The sidebar's two spaces (项目 | 主机). Each keeps its own filter, search and selection.
  const [initialSidebar] = useState(() => { try { return loadSidebarState(localStorage); } catch { return loadSidebarState(undefined); } });
  const [filter, setFilter] = useState<SidebarFilter>(initialSidebar.projectFilter);
  const [chosenSpace, setChosenSpace] = useState<SidebarSpace>(initialSidebar.space);
  const space = effectiveSpace(chosenSpace, remoteEnabled);
  const [hostFilter, setHostFilter] = useState<HostFilter>(initialSidebar.hostFilter);
  const [pinnedHosts, setPinnedHosts] = useState(() => { try { return savedIdSet(localStorage.getItem(PINNED_HOSTS_KEY)); } catch { return new Set<string>(); } });
  useEffect(() => {
    try { localStorage.setItem(SIDEBAR_FILTER_KEY, filter); } catch { /* In-memory fallback. */ }
  }, [filter]);
  useEffect(() => {
    try { localStorage.setItem(SIDEBAR_SPACE_KEY, chosenSpace); } catch { /* In-memory fallback. */ }
  }, [chosenSpace]);
  useEffect(() => {
    try { localStorage.setItem(HOST_FILTER_KEY, hostFilter); } catch { /* In-memory fallback. */ }
  }, [hostFilter]);
  useEffect(() => {
    try { localStorage.setItem(PINNED_HOSTS_KEY, JSON.stringify([...pinnedHosts])); } catch { /* In-memory fallback. */ }
  }, [pinnedHosts]);
  const [quickOpen, setQuickOpen] = useState(false);
  const [quickSessions, setQuickSessions] = useState<ProjectAgentSession[]>([]);
  const loadingQuickSessions = useRef(false);
  const loadQuickSessions = useCallback(() => {
    if (loadingQuickSessions.current) return;
    loadingQuickSessions.current = true;
    void loadAgentIndex<ProjectAgentSession[]>('terminal_agent_project_sessions', {}, setQuickSessions).catch(() => {})
      .finally(() => { loadingQuickSessions.current = false; });
  }, []);
  useEffect(loadQuickSessions, [loadQuickSessions]);
  const quickOpenRef = useRef(quickOpen);
  quickOpenRef.current = quickOpen;
  const [groupForm, setGroupForm] = useState<{ action: 'create' | 'rename' | 'delete'; group?: ProjectGroup } | null>(null);
  const gitInfos = useProjectGitInfos(projects);
  const projectAgents = useMemo(() => agentsByProject(Object.values(terminals)), [terminals]);
  const attentionProjects = useMemo(() => new Set(Object.values(terminals)
    .filter(terminal => terminal.agent ? agentNeedsAttention(terminal.agent) : terminal.attention)
    .map(terminal => terminal.projectId)), [terminals]);
  const completions = useMemo(() => {
    const result = new Map<string, TerminalCompletion>();
    for (const terminal of Object.values(terminals)) {
      const completion = terminal.completion;
      if (!terminal.agent && completion && (result.get(terminal.projectId)?.endedAt ?? -1) < completion.endedAt) {
        result.set(terminal.projectId, completion);
      }
    }
    return result;
  }, [terminals]);
  const changedProjects = useMemo(() => new Set(projects.filter(project => (gitInfos[project.id]?.changes ?? 0) > 0).map(project => project.id)), [projects, gitInfos]);
  const [conflicts, setConflicts] = useState<PortConflict[]>([]);
  const [runtimes, setRuntimes] = useState<Record<string, ProjectRuntimeStatus>>({});
  const projectStatuses: Record<string, ProjectStatus> = useMemo(() => Object.fromEntries(Object.entries(runtimes).map(([id, runtime]) => [id, runtime.status])), [runtimes]);
  const applyRuntime = useCallback((updates: ProjectRuntimeStatus[]) => {
    setRuntimes(previous => {
      let changed = false;
      const next = { ...previous };
      for (const runtime of updates) {
        const current = previous[runtime.projectId];
        if (current && runtime.revision < current.revision) continue;
        if (current && (Object.keys(runtime) as (keyof ProjectRuntimeStatus)[]).every(key =>
          key === 'services' ? sameServiceStatuses(current.services, runtime.services) : current[key] === runtime[key])) continue;
        next[runtime.projectId] = runtime;
        changed = true;
      }
      return changed ? next : previous;
    });
  }, []);
  const refreshRuntime = useCallback(async () => {
    applyRuntime(await invoke<ProjectRuntimeStatus[]>('get_projects_runtime_status'));
  }, [applyRuntime]);
  const { enqueue: enqueueLogs, flush: flushLogs, clear: clearLogs } = projectLogs;
  const [activeLogProject, setActiveLogProject] = useState<ProjectConfig | null>(null);
  const [activeLogTarget, setActiveLogTarget] = useState<string>();
  const [loading, setLoading] = useState(true);
  const [projectsLoaded, setProjectsLoaded] = useState(false);
  const [{ selection, activeSlots }, setProjectNavigation] = useState<{
    selection: ProjectSelection | null;
    activeSlots: Record<string, number>;
  }>({ selection: null, activeSlots: {} });
  const setSelection = useCallback((selection: ProjectSelection) => {
    setRemote(null);
    setChosenSpace('projects');
    setProjectNavigation(previous => ({ ...previous, selection }));
  }, []);
  const selectTerminalSlot = useCallback((projectId: string, slot: number) => {
    setRemote(null);
    setChosenSpace('projects');
    setProjectNavigation(previous => ({
      selection: { projectId, view: 'terminal' },
      activeSlots: { ...previous.activeSlots, [projectId]: slot },
    }));
  }, []);
  const selectProject = useCallback((projectId: string) => {
    setActiveLogProject(null);
    const slot = firstOpenedTerminalSlot(projectId, Object.values(getTerminalSnapshot()));
    if (slot === undefined) setSelection({ projectId, view: 'overview' });
    else selectTerminalSlot(projectId, slot);
  }, [selectTerminalSlot, setSelection]);
  const previousTerminals = useRef(terminals);
  useLayoutEffect(() => {
    const before = previousTerminals.current;
    previousTerminals.current = terminals;
    setProjectNavigation(navigation => {
      const previous = navigation.activeSlots;
      let next = previous;
      let selected = navigation.selection;
      for (const [projectId, slot] of Object.entries(previous)) {
        if (terminals[terminalKey(projectId, slot)]?.sessionId) continue;
        const replacement = terminalSelectionAfterClose(slot, getProjectTerminalSlots(projectId, before),
          getProjectTerminalSlots(projectId, terminals));
        if (next === previous) next = { ...previous };
        if (replacement !== undefined) next[projectId] = replacement;
        else {
          delete next[projectId];
          if (selected?.projectId === projectId && selected.view === 'terminal') selected = { projectId, view: 'overview' };
        }
      }
      return next === previous ? navigation : { selection: selected, activeSlots: next };
    });
  }, [terminals]);
  const [focusedTerminal, setFocusedTerminal] = useState<{ projectId: string; slot: number; left: number; right?: number }>();
  const onFocusedTerminal = useCallback((projectId: string, slot: number, left: number, right?: number) => {
    setFocusedTerminal(previous => previous?.projectId === projectId && previous.slot === slot && previous.left === left &&
      previous.right === right ? previous : { projectId, slot, left, right });
  }, []);
  // The host space with no host open shows a prompt instead of the (hidden) project.
  const hostPlaceholder = space === 'hosts' && !remoteHost;
  const watchedProjectId = quickOpen || hostPlaceholder ? null : remoteHost
    ? remote?.view === 'terminal' && remoteSlot !== undefined ? remoteTerminalId(remoteHost.id) : null
    : selection?.view === 'terminal' ? selection.projectId : null;
  const watchedLeft = watchedProjectId ? (remoteHost ? remoteSlot ?? 1 : activeSlots[watchedProjectId] ?? 1) : null;
  const focusedPane = watchedProjectId && focusedTerminal?.projectId === watchedProjectId &&
    focusedTerminal.left === watchedLeft ? focusedTerminal : undefined;
  const watchedSlot = focusedPane?.slot ?? watchedLeft;
  const watchedRight = focusedPane?.right;
  const watchedSession = watchedProjectId && watchedSlot ? terminals[terminalKey(watchedProjectId, watchedSlot)]?.sessionId : undefined;
  const reportedTerminal = useRef<string | null>();
  const focusRequests = useRef(Promise.resolve());
  useEffect(() => {
    const report = (projectId: string | null, slot: number | null, visibleSlots: number[] = []) => {
      const key = projectId && slot && watchedSession ? watchedSession + ':' + visibleSlots.join(',') : null;
      if (reportedTerminal.current === key) return;
      reportedTerminal.current = key;
      focusRequests.current = focusRequests.current.catch(() => {}).then(() =>
        invoke<void>('terminal_focus', { projectId, slot, visibleSlots, sessionId: projectId ? watchedSession : null }),
      );
      void focusRequests.current.catch(error => toast.error(`更新终端关注状态失败：${error}`));
    };
    const update = () => {
      if (watchedSession && document.visibilityState === 'visible' && document.hasFocus()) {
        report(watchedProjectId, watchedSlot, [watchedLeft, watchedRight].filter((slot): slot is number => slot != null));
      }
      else report(null, null);
    };
    const blur = () => report(null, null);
    update();
    window.addEventListener('focus', update);
    window.addEventListener('blur', blur);
    window.addEventListener('pagehide', blur);
    document.addEventListener('visibilitychange', update);
    return () => {
      window.removeEventListener('focus', update);
      window.removeEventListener('blur', blur);
      window.removeEventListener('pagehide', blur);
      document.removeEventListener('visibilitychange', update);
    };
  }, [watchedProjectId, watchedSlot, watchedLeft, watchedRight, watchedSession]);
  const [searches, setSearches] = useState<SpaceMemory>(emptySpaceMemory);
  const searchQuery = searches[space];
  const setProjectSearch = useCallback((query: string) => setSearches(previous => withSearch(previous, 'projects', query)), []);
  const setHostSearch = useCallback((query: string) => setSearches(previous => withSearch(previous, 'hosts', query)), []);
  const searchInput = useRef<HTMLInputElement>(null);
  const visibleProjects = useMemo(() => filterSidebarProjects(projects, groups, filter, searches.projects, projectStatuses, attentionProjects, changedProjects),
    [projects, groups, searches.projects, filter, projectStatuses, attentionProjects, changedProjects]);
  const shortcutProjects = useMemo(() => visibleProjects.filter(project => !project.archived), [visibleProjects]);
  const visibleHostHeadings = useMemo(() => hostHeadings(hosts, { query: searches.hosts, filter: hostFilter, active: activeHosts, pinned: pinnedHosts }),
    [hosts, searches.hosts, hostFilter, activeHosts, pinnedHosts]);
  // In the host space, ⌘1–9 pick hosts in the order the sidebar lists them.
  const shortcutHosts = useMemo(() => hostNavigation(visibleHostHeadings), [visibleHostHeadings]);
  const selectedProject = projects.find(project => project.id === selection?.projectId);
  const currentNavigation = {
    space, remoteEnabled, projects: shortcutProjects, hosts: shortcutHosts, project: remoteHost || hostPlaceholder ? undefined : selectedProject,
    view: remoteHost || hostPlaceholder ? 'overview' : selection?.view || 'overview', selection, activeSlots,
    terminal: watchedProjectId && watchedSlot ? { projectId: watchedProjectId, slot: watchedSlot } : undefined,
    remote: remoteHost && remote ? { hostId: remoteHost.id, view: remote.view } : undefined,
  };
  const navigation = useRef(currentNavigation);
  navigation.current = currentNavigation;
  const jumpToAttention = useCallback(() => {
    // With the remote module off, host terminals keep running but are not jumped to.
    const target = nextAttentionTarget(Object.values(getTerminalSnapshot())
      .filter(terminal => navigation.current.remoteEnabled || !isRemoteTerminal(terminal.projectId)), navigation.current.terminal);
    if (!target) { toast('没有等待处理的终端'); return; }
    if (isRemoteTerminal(target.projectId)) {
      const hostId = target.projectId.slice(REMOTE_TERMINAL_PREFIX.length);
      setRemoteSlots(previous => ({ ...previous, [hostId]: target.slot }));
      setRemote({ hostId, view: 'terminal' });
      return;
    }
    if (!navigation.current.projects.some(project => project.id === target.projectId)) {
      setProjectSearch('');
      setFilter('all');
    }
    selectTerminalSlot(target.projectId, target.slot);
  }, [selectTerminalSlot, setProjectSearch]);
  const [reordering, setReordering] = useState(false);
  const reorderPending = useRef(false);
  const [projectForm, setProjectForm] = useState<{ project?: ProjectConfig; inspection?: ProjectDirInspection; focusPort?: DashboardConflict; scanOnOpen?: boolean } | null>(null);
  const [deleteProject, setDeleteProject] = useState<ProjectConfig | null>(null);
  const [externalStop, setExternalStop] = useState<{ project: ProjectConfig; owners: PortOwner[]; restart: boolean } | null>(null);
  const [stopAllOpen, setStopAllOpen] = useState(false);
  const managedProjects = projects.filter(project => runtimes[project.id]?.isManaged);
  const externalRequest = useRef(false);
  const dialogOpen = useRef(false);
  dialogOpen.current = !!(projectForm || deleteProject || activeLogProject || externalStop || stopAllOpen || settingsOpen || quickOpen || groupForm
    || hostForm || importOpen || deleteHost || externalRequest.current || updater.isModalOpen);
  useEffect(() => {
    const unlisten = listen('bento-close-shortcut', () => {
      const remote = navigation.current.remote;
      const remoteView = remote?.view;
      // ⌘W closes an open file in the editor, like a terminal tab; elsewhere it hides the window.
      const editorTab = remote?.view === 'files' && activeEditor(remote.hostId) !== null;
      if (!editorTab && (remoteView ? remoteView !== 'terminal' : navigation.current.view !== 'terminal')) {
        void getCurrentWindow().hide().catch(error => toast.error(String(error)));
      } else if (!dialogOpen.current && !document.querySelector('[role="dialog"][data-state="open"]')) {
        closeActiveTab.current?.();
      }
    });
    return () => { void unlisten.then(stop => stop()); };
  }, []);
  const openQuickSwitcher = useCallback(() => {
    if (dialogOpen.current) return;
    terminalControls.current?.closeFind();
    dialogOpen.current = true;
    setQuickOpen(true);
    loadQuickSessions();
  }, [loadQuickSessions]);
  const closeQuickSwitcher = useCallback(() => { setQuickOpen(false); quickOpenRef.current = false; dialogOpen.current = false; }, []);
  const openSettings = useCallback(() => {
    if (dialogOpen.current) return;
    dialogOpen.current = true;
    setSettingsOpen(true);
  }, []);
  // 「重启并复检」后自动回到系统权限页展示复检结果；已有对话框时，关闭后再打开一次。
  const dialogBusy = dialogOpen.current;
  const restartRecheckShown = useRef(false);
  useEffect(() => {
    if (permissions.restartRecheck === null) {
      restartRecheckShown.current = false;
      return;
    }
    if (restartRecheckShown.current || dialogOpen.current) return;
    restartRecheckShown.current = true;
    dialogOpen.current = true;
    setSettingsCategory('permissions');
    setSettingsOpen(true);
  }, [permissions.restartRecheck, dialogBusy]);
  const openProjectConfig = useCallback((project: ProjectConfig, focusPort?: DashboardConflict, scanOnOpen = false) => {
    if (dialogOpen.current) return;
    dialogOpen.current = true;
    setProjectForm({ project, focusPort, scanOnOpen });
  }, []);
  const handleRevealPath = useCallback((path: string) => {
    void invoke('reveal_path', { path }).catch(error => toast.error(`定位路径失败 · ${error}`));
  }, []);
  const openProjectLogs = useCallback((project: ProjectConfig, entry?: string) => {
    flushLogs();
    setActiveLogTarget(entry);
    setActiveLogProject(project);
  }, [flushLogs]);
  const openCreate = useCallback((inspection?: ProjectDirInspection) => {
    if (dialogOpen.current) return;
    setFolderDropName(null);
    dialogOpen.current = true;
    setProjectForm({ inspection });
  }, []);

  const creatingTerminals = useRef(new Set<string>());
  const openTerminal = useCallback(async (projectId: string) => {
    if (dialogOpen.current || creatingTerminals.current.has(projectId)) return;
    creatingTerminals.current.add(projectId);
    try {
      const slot = await createTerminal(projectId);
      selectTerminalSlot(projectId, slot);
    } catch (error) {
      toast.error(String(error));
    } finally {
      creatingTerminals.current.delete(projectId);
    }
  }, [selectTerminalSlot]);

  const hostViews = useRef<Record<string, RemoteView>>(loadHostViews());
  useEffect(() => {
    if (!remote || hostViews.current[remote.hostId] === remote.view) return;
    hostViews.current = { ...hostViews.current, [remote.hostId]: remote.view };
    try { localStorage.setItem(HOST_VIEWS_KEY, JSON.stringify(hostViews.current)); } catch { /* storage full or blocked */ }
  }, [remote]);
  const openRemoteTerminal = useCallback(async (hostId: string) => {
    const id = remoteTerminalId(hostId);
    if (dialogOpen.current || creatingTerminals.current.has(id)) return;
    creatingTerminals.current.add(id);
    try {
      const slot = await createTerminal(id);
      setActiveLogProject(null);
      setRemoteSlots(previous => ({ ...previous, [hostId]: slot }));
      setRemote({ hostId, view: 'terminal' });
    } catch (error) {
      toast.error(String(error));
    } finally {
      creatingTerminals.current.delete(id);
    }
  }, []);
  const selectHost = useCallback((hostId: string) => {
    setActiveLogProject(null);
    // A host reopens on the view it was left on: files stay files, unlike a project.
    if (hostViews.current[hostId] === 'files') { setRemote({ hostId, view: 'files' }); return; }
    const slots = getProjectTerminalSlots(remoteTerminalId(hostId));
    if (slots.length) setRemote({ hostId, view: 'terminal' });
    else void openRemoteTerminal(hostId);
  }, [openRemoteTerminal]);
  const hostAction = useCallback((action: RemoteHostAction, host: SshHost) => {
    if (dialogOpen.current) return;
    if (action === 'terminal') void openRemoteTerminal(host.id);
    else if (action === 'files') { setActiveLogProject(null); setRemote({ hostId: host.id, view: 'files' }); }
    else if (action === 'edit') { dialogOpen.current = true; setHostForm({ host }); }
    else if (action === 'pin') setPinnedHosts(previous => toggled(previous, host.id));
    else { dialogOpen.current = true; setDeleteHost(host); }
  }, [openRemoteTerminal]);
  // Each space remembers what it showed: switching back to 主机 reopens the last host, 项目 the project.
  const lastRemote = useRef<{ hostId: string; view: RemoteView } | null>(null);
  useEffect(() => {
    if (!remoteHost || !remote) return;
    lastRemote.current = remote;
    // Opening a host from anywhere (⌘P, a terminal tab, ⌘⇧U) brings its space forward.
    if (remoteEnabled) setChosenSpace('hosts');
  }, [remoteHost?.id, remote, remoteEnabled]);
  const hostsRef = useRef(hosts);
  hostsRef.current = hosts;
  const changeSpace = useCallback((next: SidebarSpace) => {
    if (next === 'hosts' && !navigation.current.remoteEnabled) return;
    setChosenSpace(next);
    if (next === 'projects') { setRemote(null); return; }
    const last = lastRemote.current;
    if (last && hostsRef.current.some(host => host.id === last.hostId)) { setActiveLogProject(null); setRemote(last); }
  }, []);
  const lastSpaceToggle = useRef(0);
  const toggleSpace = useCallback(() => {
    lastSpaceToggle.current = Date.now();
    changeSpace(navigation.current.space === 'hosts' ? 'projects' : 'hosts');
  }, [changeSpace]);
  // Turning the module off keeps every host, key and open session; a host on screen gives way to the projects.
  const wasRemoteEnabled = useRef(remoteEnabled);
  useEffect(() => {
    const was = wasRemoteEnabled.current;
    wasRemoteEnabled.current = remoteEnabled;
    void invoke('set_space_menu_enabled', { enabled: remoteEnabled }).catch(() => undefined);
    if (!was || remoteEnabled) return;
    setRemote(null);
    const live = Object.values(getTerminalSnapshot()).filter(terminal => terminal.alive && isRemoteTerminal(terminal.projectId)).length;
    if (live) toast(`已隐藏远程主机，${live} 个主机终端仍在后台运行`, { description: '重新打开「远程主机（SSH）」即可回到它们' });
  }, [remoteEnabled]);
  const turnOnRemote = useCallback(() => {
    if (!navigation.current.remoteEnabled) void changeFeature('remote.enabled', true);
  }, [changeFeature]);
  /** Clears the host search and filter when they would hide `hostId`, like a project picked in ⌘P. */
  const revealHost = useCallback((hostId: string) => {
    if (navigation.current.hosts.some(host => host.id === hostId)) return;
    setHostSearch('');
    setHostFilter('all');
  }, [setHostSearch]);
  const addHost = useCallback((source: 'form' | 'import' | 'termius') => {
    if (dialogOpen.current) return;
    dialogOpen.current = true;
    if (source === 'form') setHostForm({});
    else setImportOpen(source === 'termius' ? 'termius' : 'sshConfig');
  }, []);

  const openAgent = useCallback(async (projectId: string, argv: AgentArgv) => {
    if (dialogOpen.current || creatingTerminals.current.has(projectId)) return;
    creatingTerminals.current.add(projectId);
    try {
      await activateAgentTerminal(projectId, argv, terminal => {
        registerTerminalResult(terminal);
        selectTerminalSlot(terminal.projectId, terminal.slot);
        requestAnimationFrame(() => getTerminal(terminal.projectId, terminal.slot)?.focus());
      }, prepareTerminalInput);
    } catch (error) {
      toast.error(String(error));
    } finally {
      creatingTerminals.current.delete(projectId);
    }
  }, [selectTerminalSlot]);

  const openQuickAgent = useCallback((projectId: string, argv: AgentArgv) => {
    closeQuickSwitcher();
    setProjectSearch('');
    setFilter('all');
    void openAgent(projectId, argv);
  }, [closeQuickSwitcher, openAgent, setProjectSearch]);

  useEffect(() => {
    const captured = new Set<string>();
    let composing = false;
    const startComposition = () => { composing = true; };
    const endComposition = () => { composing = false; };
    const onShortcut = (event: KeyboardEvent) => {
      const physicalKey = event.code || event.key;
      if (event.type !== 'keydown' && captured.has(physicalKey)) {
        event.preventDefault();
        event.stopPropagation();
        if (event.type === 'keyup') captured.delete(physicalKey);
        return;
      }
      if (composing || event.isComposing || event.keyCode === 229) return;
      if (quickOpenRef.current) {
        // Panel actions may close the dialog on keydown; swallow their later
        // keypress/keyup events before focus returns to an existing terminal.
        if (event.type === 'keydown' && (['Enter', 'Escape', 'ArrowUp', 'ArrowDown'].includes(event.key)
          || (event.metaKey && ['t', 'n', 'd'].includes(event.key.toLowerCase())))) captured.add(physicalKey);
        return;
      }
      const inTerminal = navigation.current.view === 'terminal';
      const finding = inTerminal && terminalControls.current?.isFindOpen();
      if (finding && event.key === 'Escape' && !event.metaKey && !event.ctrlKey && !event.altKey
          && !dialogOpen.current && !document.querySelector('[role="dialog"][data-state="open"]')) {
        event.preventDefault();
        event.stopPropagation();
        if (event.type === 'keydown') {
          captured.add(physicalKey);
          terminalControls.current?.closeFind();
        }
        return;
      }
      const key = event.key.toLowerCase();
      // The file editor has its own ⌘F / ⌘G search.
      if ((key === 'f' || key === 'g') && event.target instanceof Element && event.target.closest('.cm-editor')) return;
      // ⌃⌘1-3 also sit in the Window menu; switching to the same tier twice is harmless.
      const sizeTier = windowSizeShortcut(event);
      if (sizeTier) {
        event.preventDefault();
        event.stopPropagation();
        if (event.type !== 'keydown') return;
        captured.add(physicalKey);
        if (!event.repeat) void changeWindowSize(sizeTier).then(error => { if (error) toast.error(error); });
        return;
      }
      // ⌘⇧H switches 项目 / 主机 (also in the Window menu). With the module off it does nothing here.
      if (event.metaKey && event.shiftKey && !event.altKey && !event.ctrlKey && (event.code === 'KeyH' || key === 'h') && navigation.current.remoteEnabled) {
        event.preventDefault();
        event.stopPropagation();
        if (event.type !== 'keydown') return;
        captured.add(physicalKey);
        if (!event.repeat && !dialogOpen.current && !document.querySelector('[role="dialog"][data-state="open"]')) toggleSpace();
        return;
      }
      const reveal = event.altKey && !event.shiftKey && (event.code === 'KeyR' || key === 'r');
      if (!event.metaKey || event.ctrlKey || (event.altKey && !reveal)) return;
      const focusShortcut = inTerminal && event.shiftKey && key === 'enter';
      const splitShortcut = inTerminal && !event.shiftKey && key === 'd';
      const cycle = event.shiftKey && ['BracketLeft', 'BracketRight'].includes(event.code) && inTerminal;
      const zoomIn = inTerminal && (event.code === 'Equal' || key === '=' || key === '+');
      const zoomOut = inTerminal && !event.shiftKey && (event.code === 'Minus' || key === '-');
      const zoomReset = inTerminal && !event.shiftKey && (event.code === 'Digit0' || key === '0');
      const jump = event.shiftKey && (event.code === 'KeyU' || key === 'u');
      const findNext = finding && key === 'g';
      if (!reveal && !focusShortcut && !splitShortcut && !cycle && !zoomIn && !zoomOut && !zoomReset && !jump && !findNext
          && (event.shiftKey || (key !== 'p' && key !== 't' && key !== 'n' && key !== 'f' && key !== ',' && !/^[1-9]$/.test(key)))) return;
      event.preventDefault();
      event.stopPropagation();
      // xterm also handles keyup; swallowing the complete shortcut keeps focus
      // in search and prevents a later event from reaching the old terminal.
      if (event.type !== 'keydown') return;
      captured.add(physicalKey);
      if (dialogOpen.current || document.querySelector('[role="dialog"][data-state="open"]')) return;
      const project = navigation.current.project;
      if (reveal) { if (project && !event.repeat) handleRevealPath(project.path); }
      else if (key === 'p' && !event.repeat) openQuickSwitcher();
      else if (focusShortcut) { if (!event.repeat) toggleFocusMode(); }
      else if (splitShortcut) { if (!event.repeat) toggleSplit(); }
      else if (zoomIn || zoomOut || zoomReset) {
        void changeFontSize(current => zoomReset ? DEFAULT_TERMINAL_FONT_SIZE : clampTerminalFontSize(current + (zoomIn ? 1 : -1)));
      } else if (jump) {
        if (!event.repeat) jumpToAttention();
      } else if (findNext) terminalControls.current?.navigateFind(event.shiftKey);
      else if (cycle) {
        const projectId = navigation.current.selection?.projectId;
        if (!projectId) return;
        const slots = getProjectTerminalSlots(projectId);
        if (!slots.length) return;
        const index = slots.indexOf(navigation.current.activeSlots[projectId] ?? 1);
        const direction = event.code === 'BracketLeft' ? -1 : 1;
        selectTerminalSlot(projectId, slots[(index + direction + slots.length) % slots.length]);
      } else if (key === 't') {
        const remoteHostId = navigation.current.remote?.hostId;
        const projectId = navigation.current.selection?.projectId;
        if (event.repeat) return;
        if (remoteHostId) void openRemoteTerminal(remoteHostId);
        else if (projectId && navigation.current.space !== 'hosts') void openTerminal(projectId);
      } else if (key === ',') {
        if (project && navigation.current.view === 'overview') openProjectConfig(project);
        else openSettings();
      }
      else if (key === 'n' && !event.repeat) {
        // In the host space ⌘N adds a host, like its footer button.
        if (navigation.current.space === 'hosts') addHost('form'); else openCreate();
      }
      else if (key === 'f') {
        if (inTerminal) terminalControls.current?.openFind();
        else { searchInput.current?.focus(); searchInput.current?.select(); }
      }
      else if (navigation.current.space === 'hosts') {
        const host = navigation.current.hosts[Number(key) - 1];
        if (host) selectHost(host.id);
      } else {
        const project = navigation.current.projects[Number(key) - 1];
        if (project) selectProject(project.id);
      }
    };
    for (const type of ['keydown', 'keypress', 'keyup'] as const) window.addEventListener(type, onShortcut, true);
    window.addEventListener('compositionstart', startComposition, true);
    window.addEventListener('compositionend', endComposition, true);
    sidebarDropContext = { isDialogOpen: () => dialogOpen.current, openCreate, showHover: setFolderDropName };
    const unlisten = getCurrentWebview().onDragDropEvent(({ payload }) => { void handleSidebarDragDrop(payload); });
    return () => {
      for (const type of ['keydown', 'keypress', 'keyup'] as const) window.removeEventListener(type, onShortcut, true);
      window.removeEventListener('compositionstart', startComposition, true);
      window.removeEventListener('compositionend', endComposition, true);
      sidebarDropContext = undefined;
      sidebarDragPaths = [];
      void unlisten.then((stop) => stop());
    };
  }, [openCreate, openSettings, openProjectConfig, handleRevealPath, openQuickSwitcher, openTerminal, openRemoteTerminal, selectHost,
    selectProject, selectTerminalSlot, changeFontSize, changeWindowSize, toggleFocusMode, toggleSplit, jumpToAttention, toggleSpace, addHost]);

  useEffect(() => {
    // The Window menu's 切换项目 / 主机. A ⌘⇧H the page already handled may also reach the menu; skip that echo.
    const unlisten = listen('bento-toggle-space', () => {
      if (Date.now() - lastSpaceToggle.current < 400 || dialogOpen.current) return;
      toggleSpace();
    });
    return () => { void unlisten.then(stop => stop()); };
  }, [toggleSpace]);

  useEffect(() => {
    const unlisten = listen('bento-open-settings', openSettings);
    return () => { void unlisten.then(stop => stop()); };
  }, [openSettings]);

  useEffect(() => {
    // A Window menu switch that could not resize (for example in full screen).
    const unlisten = listen<string>('bento-window-size-error', ({ payload }) => toast.error(payload));
    return () => { void unlisten.then(stop => stop()); };
  }, []);

  // A project folder dropped on the desktop pet: the pet brings Bento forward and hands it over here.
  // Each hand-over is acknowledged (the pet resends until then) and opened once. With another dialog
  // open, it waits and opens the 添加项目 page as soon as that dialog closes.
  const pendingPetDrop = useRef<ProjectDirInspection | null>(null);
  const handledPetDrops = useRef(new Set<string>());
  useEffect(() => {
    const unlisten = listen<{ token: string; from: string; inspection: ProjectDirInspection }>('bento-pet-drop', ({ payload }) => {
      void emitTo(payload.from, 'bento-pet-drop-ack', payload.token).catch(() => undefined);
      if (handledPetDrops.current.has(payload.token)) return;
      handledPetDrops.current.add(payload.token);
      if (dialogOpen.current) {
        pendingPetDrop.current = payload.inspection;
        toast.info(`关闭当前窗口后添加「${payload.inspection.name}」`);
        return;
      }
      openCreate(payload.inspection);
    });
    return () => { void unlisten.then(stop => stop()); };
  }, [openCreate]);
  useEffect(() => {
    if (dialogOpen.current || !pendingPetDrop.current) return;
    const next = pendingPetDrop.current;
    pendingPetDrop.current = null;
    openCreate(next);
  });

  useEffect(() => {
    if (updater.isModalOpen) setSettingsOpen(false);
  }, [updater.isModalOpen]);

  useEffect(() => {
    const unlisten = listen<{ projectId: string; slot?: number | null; terminal?: boolean }>('apphub-select-project', ({ payload }) => {
      if (!navigation.current.projects.some(project => project.id === payload.projectId)) { setProjectSearch(''); setFilter('all'); }
      const snapshot = Object.values(getTerminalSnapshot());
      const slot = payload.slot ?? (payload.terminal ? firstOpenedTerminalSlot(payload.projectId, snapshot) : undefined);
      if (slot != null && getTerminalSnapshot()[terminalKey(payload.projectId, slot)]?.sessionId) selectTerminalSlot(payload.projectId, slot);
      else if (payload.terminal) void openTerminal(payload.projectId);
      else selectProject(payload.projectId);
    });
    return () => { void unlisten.then(stop => stop()); };
  }, [selectProject, selectTerminalSlot, openTerminal]);

  useEffect(() => {
    if (!projectsLoaded) return;
    let active = true;
    const reveal = async () => {
      if (!active) return;
      const target = await invoke<{ projectId: string; slot: number; sessionId: string } | null>('take_terminal_notification');
      if (!active || !target) return;
      if (getTerminalSnapshot()[terminalKey(target.projectId, target.slot)]?.sessionId !== target.sessionId) return;
      if (!navigation.current.projects.some(project => project.id === target.projectId)) { setProjectSearch(''); setFilter('all'); }
      selectTerminalSlot(target.projectId, target.slot);
    };
    const reportError = (error: unknown) => toast.error(String(error));
    const unsubscribe = listen('terminal-notification-open', () => { void reveal().catch(reportError); });
    void unsubscribe.then(reveal).catch(reportError);
    return () => { active = false; void unsubscribe.then(stop => stop()); };
  }, [projectsLoaded, selectTerminalSlot]);

  const selectedProjectId = selection?.projectId;
  useEffect(() => {
    if (selectedProjectId) void invoke('note_tray_project', { projectId: selectedProjectId }).catch(console.error);
  }, [selectedProjectId]);

  const showToast = useCallback((msg: string) => {
    toast.error(msg);
  }, []);

  useEffect(() => {
    let active = true;
    void invoke<Record<string, Snippet[]>>('get_snippets').then(result => {
      if (active) setSnippets(result);
    }).catch(error => { if (active) showToast(`读取常用命令失败：${error}`); });
    return () => { active = false; };
  }, [showToast]);

  // Fetch projects and current status
  const loadProjects = useCallback(async () => {
    try {
      setLoading(true);
      const [res] = await Promise.all([
        invoke<ProjectsResponse>('get_projects'),
        initTerminalRegistry(showToast).catch(() => {}),
      ]);
      setProjects(res.projects);
      setGroups(res.groups);
      setProjectsLoaded(true);
      setConflicts(res.conflicts);
      const first = sidebarNavigation(res.projects, res.groups)[0] ?? res.projects[0];
      const preserved = res.projects.some(project => project.id === navigation.current.selection?.projectId);
      const slot = !preserved && first ? firstOpenedTerminalSlot(first.id, Object.values(getTerminalSnapshot())) : undefined;
      setProjectNavigation(previous => {
        if (res.projects.some(project => project.id === previous.selection?.projectId)) return previous;
        return {
          selection: first ? { projectId: first.id, view: slot === undefined ? 'overview' : 'terminal' } : null,
          activeSlots: first && slot !== undefined ? { ...previous.activeSlots, [first.id]: slot } : previous.activeSlots,
        };
      });

      // Check port in-use / runtime status
      const runtimeStatuses = await invoke<ProjectRuntimeStatus[]>('get_projects_runtime_status');
      applyRuntime(runtimeStatuses);
    } catch (err) {
      console.error('加载项目失败:', err);
      showToast(`加载项目失败: ${err}`);
    } finally {
      setLoading(false);
    }
  }, [showToast, applyRuntime]);

  const reorderProjects = useCallback(async (ids: string[], move?: { id: string; groupId: string | null }) => {
    if (reorderPending.current) return;
    reorderPending.current = true;
    setReordering(true);
    const previous = projects;
    const byId = new Map(projects.map(project => [project.id, project]));
    setProjects(ids.map(id => { const project = byId.get(id)!; return move?.id === id ? { ...project, groupId: move.groupId } : project; }));
    try {
      await invoke(move ? 'move_project' : 'reorder_projects', { ids, ...move });
      await loadProjects();
    } catch (error) {
      setProjects(previous);
      toast.error(`排序失败：${error}`);
      await loadProjects();
    } finally {
      reorderPending.current = false;
      setReordering(false);
    }
  }, [projects, loadProjects]);

  const addGroup = useCallback(async (name: string) => {
    const group = await invoke<ProjectGroup>('add_group', { name });
    setGroups(previous => [...previous, group]);
    return group;
  }, []);
  const updateGroup = useCallback(async (id: string, changes: { name?: string; collapsed?: boolean }) => {
    await invoke('update_group', { id, ...changes });
    setGroups(previous => previous.map(group => group.id === id ? { ...group, ...changes } : group));
  }, []);
  const reorderGroups = useCallback(async (ids: string[]) => {
    if (reorderPending.current) return;
    reorderPending.current = true;
    setReordering(true);
    try {
      await invoke('reorder_groups', { ids });
      setGroups(previous => ids.map((id, sortOrder) => ({ ...previous.find(group => group.id === id)!, sortOrder })));
    } catch (error) { toast.error(`分组排序失败：${error}`); await loadProjects(); }
    finally { reorderPending.current = false; setReordering(false); }
  }, [loadProjects]);
  const setProjectFlags = useCallback(async (id: string, flags: { pinned?: boolean; archived?: boolean }) => {
    try {
      await invoke('set_project_flags', { id, ...flags });
      setProjects(previous => previous.map(project => project.id === id ? { ...project, ...flags } : project));
    } catch (error) { toast.error(`保存项目状态失败：${error}`); }
  }, []);

  // Set up event listeners and periodic status polling
  useEffect(() => {
    loadProjects();

    // Periodic port status check (detects externally started/stopped projects)
    const poll = async () => {
      try {
        await refreshRuntime();
      } catch (err) {
        // silent fail in polling
      }
    };
    let interval: ReturnType<typeof setInterval> | undefined;
    const onVisibilityChange = () => {
      clearInterval(interval);
      interval = undefined;
      if (document.visibilityState === 'visible') {
        void poll();
        interval = setInterval(poll, 2500);
      }
    };
    if (document.visibilityState === 'visible') interval = setInterval(poll, 2500);
    document.addEventListener('visibilitychange', onVisibilityChange);

    const unlistenLogPromise = listen<LogPayload>('project-log', (event) => {
      const payload = event.payload;
      enqueueLogs(payload.projectId, [payload]);
    });
    const unlistenBatchPromise = listen<LogBatchPayload>('project-log-batch', ({ payload }) => {
      enqueueLogs(payload.projectId, payload.entries);
    });
    const unlistenRunPromise = listen<string>('project-run-started', ({ payload }) => clearLogs(payload));

    const unlistenStatusPromise = listen<StatusPayload>('project-status', (event) => {
      applyRuntime([event.payload]);
    });

    return () => {
      clearInterval(interval);
      document.removeEventListener('visibilitychange', onVisibilityChange);
      unlistenLogPromise.then((unlisten) => unlisten());
      unlistenBatchPromise.then((unlisten) => unlisten());
      unlistenRunPromise.then((unlisten) => unlisten());
      unlistenStatusPromise.then((unlisten) => unlisten());
    };
  }, [loadProjects, applyRuntime, refreshRuntime, enqueueLogs, clearLogs]);

  // Actions
  const handleStart = async (id: string) => {
    try {
      await invoke('start_project', { id });
    } catch (err) {
      console.error('启动失败:', err);
      showToast(`启动失败: ${err}`);
    }
  };

  const handleRunCommand = async (id: string, command: string, snippet = false) => {
    if (dialogOpen.current) return;
    try {
      const inActivePane = snippet && selection?.projectId === id && selection.view === 'terminal' && focusedTerminal?.projectId === id;
      const slot = (inActivePane ? focusedTerminal?.slot : activeSlots[id])
        ?? firstOpenedTerminalSlot(id, Object.values(getTerminalSnapshot())) ?? 1;
      const result = await invoke<{ slot: number }>('terminal_run', { projectId: id, slot, command, currentOnly: snippet });
      if (inActivePane && result.slot === slot) terminalControls.current?.focusInput();
      else selectTerminalSlot(id, result.slot);
    } catch (error) {
      toast.error(String(error));
    }
  };

  const changeSnippet = async (projectId: string, operation: SnippetChange) => {
    const entries = await invoke<Snippet[]>('change_snippet', { projectId, operation });
    setSnippets(current => ({ ...current, [projectId]: entries }));
  };

  const stopOrRestart = async (id: string, restart: boolean) => {
    if (dialogOpen.current) return;
    try {
      const statuses = await invoke<ProjectRuntimeStatus[]>('get_projects_runtime_status');
      applyRuntime(statuses);
      const runtime = statuses.find(item => item.projectId === id);
      if (runtime?.external) {
        externalRequest.current = true;
        dialogOpen.current = true;
        const project = projects.find(item => item.id === id);
        const owners = await invoke<PortOwner[]>('get_port_owners', { id });
        if (project && owners.length) setExternalStop({ project, owners, restart });
        else { dialogOpen.current = false; await refreshRuntime(); }
      } else {
        await invoke(restart ? 'restart_project' : 'stop_project', { id });
        await refreshRuntime();
      }
    } catch (err) {
      showToast(`${restart ? '重启' : '停止'}失败: ${err}`);
      dialogOpen.current = false;
    } finally {
      externalRequest.current = false;
    }
  };
  const handleStop = (id: string) => stopOrRestart(id, false);
  const handleRestart = (id: string) => stopOrRestart(id, true);

  const handleOpenBrowser = async (port: number) => {
    try {
      await invoke('open_url', { url: `http://localhost:${port}` });
    } catch (err) {
      showToast(`打开网页失败 · ${err}`);
    }
  };

  const handleClearLogs = (id: string) => {
    clearLogs(id);
  };

  const selectedConflicts = conflicts.filter(conflict => selectedProject && conflict.projectIds.includes(selectedProject.id));
  const setDefaultService = async (serviceId: string) => {
    if (!selectedProject) return;
    try {
      await invoke('set_default_service', { id: selectedProject.id, serviceId });
      await loadProjects();
    } catch (error) {
      showToast(`设置默认服务失败：${error}`);
    }
  };
  const selectView = useCallback((next: ProjectSelection) => {
    setActiveLogProject(null);
    setSelection(next);
  }, [setSelection]);
  const selectSidebarTerminal = useCallback((projectId: string, slot: number) => {
    setActiveLogProject(null);
    selectTerminalSlot(projectId, slot);
  }, [selectTerminalSlot]);
  const createProject = useCallback(() => openCreate(), [openCreate]);
  const openStopAll = useCallback(() => {
    if (!dialogOpen.current) { dialogOpen.current = true; setStopAllOpen(true); }
  }, []);
  const inTerminal = !hostPlaceholder && !!selectedProject && selection?.view === 'terminal';
  const focusActive = inTerminal && focusMode;
  const windowSurface = useRef<HTMLDivElement>(null);
  const activeSlot = selectedProject ? activeSlots[selectedProject.id] ?? 1 : 1;
  useWindowMotion(windowSurface, focusActive);
  useButtonPressMotion();
  useEffect(() => {
    void invoke('set_traffic_light_layout', { layout: focusActive ? 'focus' : 'sidebar' })
      .catch(error => console.warn('Bento traffic lights:', error));
  }, [focusActive]);
  const projectOrder = useMemo(() => sidebarNavigation(projects, groups), [projects, groups]);
  // ⌘P lists hosts in the host space's order (置顶, groups, 未分组), whatever its search or filter.
  const paletteHosts = useMemo(() => hostNavigation(hostHeadings(hosts, { pinned: pinnedHosts })), [hosts, pinnedHosts]);
  const quickProjects = useMemo(() => [...projectOrder, ...projects.filter(project => project.archived)], [projectOrder, projects]);
  const slots = selectedProject ? getProjectTerminalSlots(selectedProject.id, terminals) : [];

  return (
    <TooltipProvider delayDuration={150}>
      <Toaster theme={settings.colorScheme} />
      <div ref={windowSurface} className="h1-window cursor-default select-none" data-terminal-view={inTerminal || undefined}
        data-focus-mode={focusActive || undefined} style={{
          '--terminal-surface': TERMINAL_THEME.background,
          '--terminal-text-color': TERMINAL_THEME.foreground,
        } as CSSProperties}>
        <div className="h1-sidebar-panel">
          <ProjectSidebar
            projects={projects}
            inactive={focusActive}
            folderDropName={folderDropName}
            groups={groups}
            visibleProjects={visibleProjects}
            searchQuery={searchQuery}
            searchInputRef={searchInput}
            onSearchChange={space === 'hosts' ? setHostSearch : setProjectSearch}
            onReorder={reorderProjects}
            reordering={reordering}
            filter={filter}
            onFilterChange={setFilter}
            attentionProjects={attentionProjects}
            projectAgents={projectAgents}
            completions={completions}
            snippets={visibleSnippets}
            onRunSnippet={(id, command) => { void handleRunCommand(id, command, true); }}
            onQuickSwitch={openQuickSwitcher}
            onUpdateGroup={updateGroup}
            onReorderGroups={reorderGroups}
            onGroupAction={(action, group) => setGroupForm({ action, group })}
            onProjectFlags={setProjectFlags}
            statuses={projectStatuses}
            conflicts={conflicts}
            selection={remoteHost ? null : selection}
            maxPerProject={settings.maxPerProject}
            loading={loading}
            projectsLoaded={projectsLoaded}
            onSelectProject={selectProject}
            onCreateTerminal={openTerminal}
            onOpenProjectLogs={openProjectLogs}
            onDeleteProject={setDeleteProject}
            onRefresh={loadProjects}
            onCreate={createProject}
            managedCount={managedProjects.length}
            onStopAll={openStopAll}
            currentVersion={updater.currentVersion}
            availableVersion={updater.update?.version}
            onCheckUpdates={updater.checkNow}
            onOpenSettings={openSettings}
            remoteEnabled={remoteEnabled}
            space={space}
            onSpaceChange={changeSpace}
            hosts={hosts}
            hostHeadings={visibleHostHeadings}
            hostFilter={hostFilter}
            onHostFilterChange={setHostFilter}
            activeHosts={activeHosts}
            pinnedHosts={pinnedHosts}
            selectedHostId={remoteHost?.id ?? null}
            onSelectHost={selectHost}
            onHostAction={hostAction}
            onAddHost={addHost}
          />
          <ProjectFocusRail projects={projects} groups={groups} active={focusActive} statuses={projectStatuses}
            selectedId={selectedProject?.id} onSelect={selectProject} onOpenSettings={openSettings} />
        </div>

        <main className="h1-main flex min-h-0 min-w-0 flex-col">
          {(hostPlaceholder || (!selectedProject && !remoteHost)) && <div data-tauri-drag-region className="h-10 shrink-0" aria-hidden="true" />}
          {remoteHost && remote ? (
            <RemoteHostView key={remoteHost.id} host={remoteHost} view={remote.view} activeSlot={remoteSlot} slots={remoteHostSlots}
              terminals={terminals} maxTerminals={settings.maxPerProject} closeActiveTab={closeActiveTab}
              onSelectFiles={() => setRemote({ hostId: remoteHost.id, view: 'files' })}
              onSelectTerminal={slot => {
                setRemoteSlots(previous => ({ ...previous, [remoteHost.id]: slot }));
                setRemote({ hostId: remoteHost.id, view: 'terminal' });
              }}
              onNewTerminal={() => openRemoteTerminal(remoteHost.id)}
              onEdit={() => hostAction('edit', remoteHost)} />
          ) : hostPlaceholder ? (
            <Empty className="h1-group flex-1" data-host-placeholder>
              <Server className="size-8 text-muted-foreground" />
              <EmptyTitle>{hosts.length ? '选择一台主机' : '还没有远程主机'}</EmptyTitle>
              <EmptyDescription>
                {hosts.length ? `在左侧点选主机打开 SSH 终端，右键可打开文件管理。⌘1–9 依次打开前 9 台，${SPACE_SHORTCUT_LABEL} 回到项目。`
                  : '添加一台服务器，或从 SSH 配置文件、Termius 导入。'}
              </EmptyDescription>
              {!hosts.length && <Button onClick={() => addHost('form')}>添加主机</Button>}
            </Empty>
          ) : projects.length === 0 ? (
            <Empty className="h1-group flex-1">
              <FolderPlus className="size-8 text-muted-foreground" />
              <EmptyTitle>暂无配置项目</EmptyTitle>
              <EmptyDescription>
                选择本地项目目录并设置启动命令，即可在这里启停项目和打开终端。
              </EmptyDescription>
              <Button onClick={() => openCreate()}>新建项目</Button>
            </Empty>
          ) : selectedProject ? (
                <ProjectCard
                  key={selectedProject.id}
                  project={selectedProject}
                  view={selection?.view ?? 'overview'}
                  slots={slots}
                  activeSlot={activeSlot}
                  terminals={terminals}
                  onJumpToAttention={jumpToAttention}
                  maxTerminals={settings.maxPerProject}
                  showQuickCommands={showQuickCommands}
                  snippets={snippets[selectedProject.id] ?? noSnippets}
                  onRunSnippet={command => { void handleRunCommand(selectedProject.id, command, true); }}
                  onChangeSnippet={change => changeSnippet(selectedProject.id, change)}
                  focused={focusActive}
                  onToggleFocus={toggleFocusMode}
                  onNewTerminal={() => openTerminal(selectedProject.id)}
                  onOpenAgent={argv => openAgent(selectedProject.id, argv)}
                  closeActiveTab={closeActiveTab}
                  terminalControls={terminalControls}
                  onFocusedTerminal={onFocusedTerminal}
                  onSelectView={view => selectView({ projectId: selectedProject.id, view })}
                  onSelectTerminal={slot => selectSidebarTerminal(selectedProject.id, slot)}
                  status={projectStatuses[selectedProject.id] || 'stopped'}
                  runtime={runtimes[selectedProject.id]}
                  conflicts={selectedConflicts}
                  onStart={handleStart}
                  onStop={handleStop}
                  onRestart={handleRestart}
                  onOpenBrowser={handleOpenBrowser}
                  onSetDefaultService={setDefaultService}
                  onRevealPath={handleRevealPath}
                  onOpenLogs={id => openProjectLogs(selectedProject, id)}
                  onClearLogs={() => handleClearLogs(selectedProject.id)}
                  onEdit={focusPort => openProjectConfig(selectedProject, focusPort)}
                />
          ) : null}
        </main>

        <UpdateDialog updater={updater} projects={managedProjects} terminalCount={terminalCount} />
        <MotionPresence>{quickOpen && <QuickSwitcher projects={quickProjects} hosts={remoteEnabled ? paletteHosts : noHosts} space={space} remoteEnabled={remoteEnabled}
          current={remoteHost ? { kind: 'host', host: remoteHost } : selectedProject ? { kind: 'project', project: selectedProject } : null}
          onSelectHost={host => { closeQuickSwitcher(); revealHost(host.id); selectHost(host.id); }}
          onHostAction={(action, host) => {
            closeQuickSwitcher();
            revealHost(host.id);
            if (action === 'terminal') void openRemoteTerminal(host.id);
            else if (action === 'files') { setActiveLogProject(null); setRemote({ hostId: host.id, view: 'files' }); }
            else hostAction(action, host);
          }}
          statuses={projectStatuses} sessions={quickSessions} onOpenAgent={openQuickAgent}
          snippets={visibleSnippets} onRunSnippet={(project, command) => {
            closeQuickSwitcher(); void handleRunCommand(project.id, command, true);
          }}
          terminalActions={inTerminal ? {
            focused: focusActive,
            onFocus: () => { closeQuickSwitcher(); toggleFocusMode(); },
            onSplit: () => { closeQuickSwitcher(); toggleSplit(); },
          } : undefined}
          onRescan={selectedProject?.runnable && !remoteHost && !hostPlaceholder ? () => { closeQuickSwitcher(); openProjectConfig(selectedProject, undefined, true); } : undefined}
          onClose={closeQuickSwitcher}
          onCreate={() => { closeQuickSwitcher(); openCreate(); }}
          onCreateGroup={() => { closeQuickSwitcher(); dialogOpen.current = true; setGroupForm({ action: 'create' }); }}
          onSelect={project => { closeQuickSwitcher(); setProjectSearch(''); setFilter('all'); selectProject(project.id); }}
          onToggle={project => { closeQuickSwitcher(); void (['running', 'starting'].includes(projectStatuses[project.id]) ? handleStop(project.id) : handleStart(project.id)); }}
          onNewTerminal={project => { closeQuickSwitcher(); setProjectSearch(''); setFilter('all'); void openTerminal(project.id); }}
          onRunCommand={(project, command) => { closeQuickSwitcher(); void handleRunCommand(project.id, command); }} />}</MotionPresence>
        <MotionPresence>{groupForm && <GroupDialog group={groupForm.group} deleting={groupForm.action === 'delete'} onClose={() => setGroupForm(null)}
          onSave={async name => {
            if (groupForm.action === 'create') await addGroup(name);
            else if (groupForm.action === 'rename') await updateGroup(groupForm.group!.id, { name });
            else { await invoke('delete_group', { id: groupForm.group!.id }); await loadProjects(); }
          }} />}</MotionPresence>
        <MotionPresence>{hostForm && <RemoteHostDialog host={hostForm.host} groups={[...new Set(hosts.flatMap(host => host.group ? [host.group] : []))]}
          onClose={() => setHostForm(null)}
          onDelete={hostForm.host ? () => { const host = hostForm.host!; setHostForm(null); dialogOpen.current = true; setDeleteHost(host); } : undefined}
          onSaved={host => {
            setHostForm(null);
            setHosts(previous => previous.some(item => item.id === host.id) ? previous.map(item => item.id === host.id ? host : item) : [...previous, host]);
            renameHostDocs(host.id, host.name);
            if (!hostForm.host) { turnOnRemote(); revealHost(host.id); setActiveLogProject(null); setRemote({ hostId: host.id, view: 'terminal' }); }
            toast.success(hostForm.host ? '已保存' : `已添加「${host.name}」`);
          }} />}</MotionPresence>
        <MotionPresence>{importOpen && <RemoteImportDialog initialSource={importOpen} onClose={() => setImportOpen(null)} onImported={result => {
          setImportOpen(null);
          void loadHosts();
          if (result.added.length || result.updated.length) { turnOnRemote(); setChosenSpace('hosts'); setRemote(null); }
          toast.success(importSummary(result));
        }} />}</MotionPresence>
        <MotionPresence>{deleteHost && <RemoteHostDeleteDialog host={deleteHost} onClose={() => setDeleteHost(null)} onDeleted={() => {
          const id = deleteHost.id;
          setDeleteHost(null);
          setHosts(previous => previous.filter(host => host.id !== id));
          closeHostDocs(id);
          setFilesConnected(id, false);
          setPinnedHosts(previous => previous.has(id) ? toggled(previous, id) : previous);
          setRemote(current => current?.hostId === id ? null : current);
        }} />}</MotionPresence>
        <MotionPresence>{settingsOpen && !updater.isModalOpen && <SettingsDialog settings={settings} updater={updater} permissions={permissions}
          category={settingsCategory} onCategoryChange={setSettingsCategory}
          onClose={() => setSettingsOpen(false)}
          onCheckUpdates={() => { setSettingsOpen(false); void updater.checkNow(); }} />}</MotionPresence>

        <MotionPresence>{projectForm && <ProjectFormDialog
          project={projectForm.project}
          initialInspection={projectForm.inspection}
          focusPort={projectForm.focusPort}
          scanOnOpen={projectForm.scanOnOpen}
          projects={projects}
          groups={groups}
          onCreateGroup={addGroup}
          status={projectForm.project ? projectStatuses[projectForm.project.id] : undefined}
          onClose={() => setProjectForm(null)}
          onSaved={async (project) => {
            await loadProjects();
            setSelection({ projectId: project.id, view: 'overview' });
            setProjectForm(null);
          }}
        />}</MotionPresence>
        <MotionPresence>{deleteProject && <ProjectDeleteDialog project={deleteProject} onClose={() => setDeleteProject(null)} onDeleted={async () => {
          const id = deleteProject.id;
          clearLogs(id, true);
          if (activeLogProject?.id === id) setActiveLogProject(null);
          await loadProjects();
          setDeleteProject(null);
        }} />}</MotionPresence>

        <MotionPresence>{externalStop && <ExternalProcessDialog
          {...externalStop}
          onClose={() => setExternalStop(null)}
          onCompleted={async () => { await refreshRuntime(); setExternalStop(null); }}
        />}</MotionPresence>

        <MotionPresence>{stopAllOpen && <StopAllProjectsDialog
          projects={managedProjects}
          onClose={() => setStopAllOpen(false)}
          onStopped={async () => { await refreshRuntime(); setStopAllOpen(false); }}
        />}</MotionPresence>

        {/* Global Terminal Logs Modal Dialog */}
        <MotionPresence>{activeLogProject && (
          <TerminalLogsModal
            project={activeLogProject}
            focusEntry={activeLogTarget}
            onClose={() => setActiveLogProject(null)}
            onClear={() => handleClearLogs(activeLogProject.id as string)}
          />
        )}</MotionPresence>
      </div>
    </TooltipProvider>
  );
}

export default App;
