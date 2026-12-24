export interface EnvVar { key: string; value: string }
export interface ExtraCommand { name: string; command: string }
export interface ProjectGroup { id: string; name: string; sortOrder: number; collapsed: boolean }

export interface Service {
  id: string;
  name: string;
  dir: string;
  port: number | null;
  key: string;
  kind?: string;
  openWeb: boolean;
  startCommand?: string;
}

export type ProjectLaunchConfig = Pick<ProjectDraft, 'path' | 'startCommand' | 'port' | 'services' | 'injectPorts' | 'env'>;
export interface ProjectLaunchPlan {
  mode: 'single' | 'shared' | 'independent';
  steps: {
    serviceId: string | null;
    dir: string;
    command: string;
    description: string;
    placeholderHint: boolean;
    portEnv: EnvVar[];
  }[];
}
export interface ScannedService extends Service { portCandidate: PortCandidate | null }
export interface StartScript { command: string; source: string }
export interface ServicePortCheck { serviceId: string; variable: string; references: string[] }
export interface PortStandardCheck { checkedFiles: string[]; services: ServicePortCheck[] }
export interface StandardScript { relativePath: string; script: string; preserved: string[]; notes: string[] }

export interface ProjectConfig {
  id: string;
  name: string;
  displayName?: string;
  description?: string;
  path: string;
  runnable: boolean;
  port?: number | null;
  services: Service[];
  injectPorts: boolean;
  startCommand: string;
  type?: 'web' | 'app' | string;
  env: EnvVar[];
  commands: ExtraCommand[];
  autoOpen: boolean;
  groupId: string | null;
  pinned: boolean;
  archived: boolean;
}

export interface ProjectDraft {
  name: string;
  displayName?: string;
  description?: string;
  path: string;
  runnable: boolean;
  port?: number | null;
  services: Service[];
  injectPorts: boolean;
  startCommand: string;
  type: 'web' | 'app';
  env: EnvVar[];
  commands: ExtraCommand[];
  autoOpen: boolean;
  groupId?: string | null;
}

export interface ProjectDirInspection {
  path: string;
  exists: boolean;
  isDir: boolean;
  name: string;
  projectType: 'web' | 'app';
  packageManager: string | null;
  commands: string[];
  port: number | null;
  portSource: string | null;
  portCandidates: PortCandidate[];
  existingProject: { id: string; name: string } | null;
  services: ScannedService[];
  startScripts: StartScript[];
  standard?: PortStandardCheck | null;
}

export interface PortCandidate {
  port: number;
  source: string;
  confidence: 'high' | 'medium' | 'low';
}

export interface PortConflictCheck {
  projectConflict: { id: string; name: string } | null;
  inUse: { owners: PortOwner[] } | null;
  reserved: string[];
  suggestion: number | null;
}

export interface PortConflict {
  port: number;
  projectIds: string[];
  projectNames: string[];
}

export interface ProjectsResponse {
  projects: ProjectConfig[];
  groups: ProjectGroup[];
  conflicts: PortConflict[];
  configPath: string;
}

export type ProjectStatus = 'stopped' | 'starting' | 'running' | 'error';

export interface RunningProjectInfo {
  projectId: string;
  pid: number;
  port?: number | null;
}

export interface ProjectRuntimeStatus {
  projectId: string;
  port?: number | null;
  actualPort?: number | null;
  status: ProjectStatus;
  isPortInUse: boolean;
  isManaged: boolean;
  external: boolean;
  pid?: number | null;
  exitCode?: number | null;
  exitSignal?: number | null;
  startedAt?: number | null;
  revision: number;
  services: ServiceRuntimeStatus[];
}

export interface ServiceRuntimeStatus {
  serviceId: string;
  port: number | null;
  actualPort?: number | null;
  listening: boolean;
  owner?: { pid: number | null; inProject: boolean } | null;
}

export interface PortOwner {
  pid: number;
  command: string;
  cwd: string | null;
  inProject: boolean;
}

export interface LogEntry {
  id: string;
  projectId: string;
  text: string;
  stream: 'stdout' | 'stderr' | 'system';
  timestamp: number;
}

export type ProjectView = 'overview' | 'files' | 'terminal' | 'git';

export interface ProjectSelection {
  projectId: string;
  view: ProjectView;
}

export interface TerminalSessionInfo {
  projectId: string;
  slot: number;
  sessionId: string;
  tabOrder?: number;
  alive: boolean;
  attention: boolean;
  agent?: TerminalAgent | null;
  agentRevision?: number;
  title?: string;
  completion?: TerminalCompletion | null;
  exitCode?: number | null;
  pid?: number | null;
}

export type AgentSessionTool = 'claude' | 'codex';
export type TerminalAgentKind = AgentSessionTool | 'devin' | 'droid' | 'gemini' | 'cursor' | 'copilot' | 'opencode'
  | 'aider' | 'qwen' | 'kimi' | 'amp' | 'crush' | 'iflow';
export type TerminalAgentState = 'thinking' | 'waiting' | 'done';

export interface TerminalAgent {
  kind: TerminalAgentKind;
  state: TerminalAgentState;
  stateStartedAt: number;
  roundStartedAt: number | null;
  acknowledged: boolean;
}

export type TerminalAgentEvent = Pick<TerminalSessionInfo, 'projectId' | 'slot' | 'sessionId'> & {
  agent: TerminalAgent | null;
  agentRevision: number;
};

export interface TerminalCompletion {
  command: string;
  elapsedMs: number;
  exitCode: number;
  endedAt: number;
}

export type TerminalAttention = Pick<TerminalSessionInfo, 'projectId' | 'slot' | 'sessionId' | 'attention'>;
export type TerminalCompletionEvent = Pick<TerminalSessionInfo, 'projectId' | 'slot' | 'sessionId' | 'completion'>;

export interface Snippet {
  id: number;
  name: string;
  command: string;
}

export type SnippetChange = { action: 'add'; name: string; command: string }
  | ({ action: 'edit' } & Snippet)
  | { action: 'delete'; id: number };

export interface TerminalOutput {
  projectId: string;
  slot: number;
  sessionId: string;
  seq: number;
  data: string;
}

export interface TerminalOpenResult {
  session: TerminalSessionInfo;
  snapshot: { data: string; seq: number };
}

export interface GitInfo {
  /** null while HEAD is detached. */
  branch: string | null;
  head: string | null;
  initial: boolean;
  upstream: string | null;
  ahead: number;
  behind: number;
  changes: number;
}

export interface DashboardGit extends GitInfo {
  files: { path: string; status: string; added: number | null; removed: number | null }[];
  latest: { subject: string; timestamp: number } | null;
}

export interface DashboardCpuPoint { at: number; value: number }
export interface DashboardUsage { cpu: number; rssKib: number; process: string | null }
export interface DashboardHealth { port: number; path: string; code: number | null; elapsedMs: number }
export type DashboardListener = 'idle' | 'listening' | 'occupied';
export interface DashboardServiceSample {
  id: string;
  port: number | null;
  actualPort?: number | null;
  state: DashboardListener;
  usage: DashboardUsage | null;
  unexpectedPorts?: number[];
}
export interface DashboardConflict {
  serviceId: string;
  port: number;
  owner: PortOwner | null;
  identity: string | null;
  suggestion: number | null;
}
export interface DashboardRun {
  startedAt: number;
  endedAt: number;
  exitCode: number | null;
  signal: number | null;
  peakKib: number | null;
  errors: number;
  external: boolean;
  services: Record<string, { port: number | null; process: string | null; health: DashboardHealth | null }>;
  releasedPorts: number[];
}
export interface DashboardSnapshot {
  sampledAt: number;
  startedAt: number | null;
  external: boolean;
  services: DashboardServiceSample[];
  total: DashboardUsage | null;
  history: Record<string, DashboardCpuPoint[]>;
  conflicts: DashboardConflict[];
  lastRun: DashboardRun | null;
}

export type SshAuthMethod = 'auto' | 'key' | 'password';
export interface SshHost {
  id: string;
  name: string;
  address: string;
  port: number;
  username: string;
  auth: SshAuthMethod;
  keyPath?: string | null;
  configAlias?: string | null;
  group?: string | null;
}
export interface SshHostDraft {
  name: string;
  address: string;
  port: number | null;
  username: string;
  auth: SshAuthMethod;
  keyPath: string | null;
  configAlias: string | null;
  group: string | null;
}
export interface SshImportCandidate {
  alias: string;
  hostName: string;
  port: number | null;
  user: string | null;
  identityFile: string | null;
  proxy: boolean;
  exists: boolean;
}
export type SshImportSource = 'sshConfig' | 'termius';
/** What an import did: hosts it added, and saved hosts it updated from the source. */
export interface SshImportResult {
  added: SshHost[];
  updated: SshHost[];
}
export interface TermiusCandidate {
  id: string;
  name: string;
  address: string;
  port: number;
  username: string;
  group: string | null;
  tags: string[];
  hasPassword: boolean;
  keyLabel: string | null;
  notes: string[];
  exists: boolean;
  importable: boolean;
}
export interface TermiusScan {
  token: string;
  source: string;
  candidates: TermiusCandidate[];
  keys: number;
  skipped: string[];
}
/** A known_hosts record of a host whose key changed (`editable`: in the file Bento may change). */
export interface HostKeyRecord { file: string; line: number; keyType: string; fingerprint: string; editable: boolean }
/** A host key problem of an SSH terminal, shown above it after the connection failed. */
export interface HostKeyIssue {
  kind: 'changed' | 'unknown' | 'mismatch';
  host: string;
  keyType: string | null;
  fingerprint: string | null;
  /** For a mismatch: the fingerprint the user had confirmed. */
  expected: string | null;
  records: HostKeyRecord[];
  userFile: string;
  canTrust: boolean;
  note: string | null;
}
export type SftpPrompt =
  | { kind: 'hostKey'; host: string; keyType: string; fingerprint: string }
  | { kind: 'hostKeyChanged'; host: string; keyType: string; fingerprint: string; records: HostKeyRecord[]; userFile: string; canTrust: boolean; note: string | null }
  | { kind: 'password'; message: string | null }
  | { kind: 'passphrase'; keyPath: string; message: string | null };
export interface SftpConnectResponse { home: string | null; prompt: SftpPrompt | null; sudo?: boolean }
export interface SftpEntry {
  name: string;
  path: string;
  kind: 'dir' | 'file' | 'link' | 'other';
  link: boolean;
  size: number | null;
  modified: number | null;
  permissions: number | null;
}
export interface SftpListing { path: string; entries: SftpEntry[] }
export interface SftpTransferProgress {
  transferId: string;
  hostId: string;
  done: number;
  total: number | null;
  /** Folder transfers: files done and in all (while scanning: found so far, 0). */
  files?: [number, number];
  /** Folder transfers: the file being copied, or the folder being scanned. */
  current?: string;
  scanning?: boolean;
}
/** A planned folder transfer, before it runs. */
export interface SftpTreePlan { files: number; dirs: number; bytes: number; conflicts: string[]; notices: number }
export interface SftpProblem { path: string; reason: string }
export interface SftpTreeSummary {
  files: number;
  filesTotal: number;
  dirs: number;
  bytes: number;
  skipped: SftpProblem[];
  failed: SftpProblem[];
  cancelled: boolean;
}
