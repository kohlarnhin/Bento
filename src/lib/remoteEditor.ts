/** Pure helpers for the remote file editor: what a double-click does, which language a file is,
 * and the labels shown in tabs and the status bar. Kept free of CodeMirror so node tests run them. */

/** The backend refuses larger files; the list offers a download instead. */
export const MAX_EDIT_BYTES = 5 * 1024 * 1024;
export const MAX_OPEN_EDITORS = 10;

export type LineEnding = 'lf' | 'crlf';

export type EditorLanguage =
  | 'javascript' | 'jsx' | 'typescript' | 'tsx' | 'json' | 'yaml' | 'toml' | 'markdown' | 'python' | 'shell' | 'go' | 'rust'
  | 'html' | 'css' | 'xml' | 'sql' | 'nginx' | 'ini' | 'dockerfile' | 'dotenv' | 'lua' | 'ruby' | 'perl' | 'diff' | 'text';

export const languageLabels: Record<EditorLanguage, string> = {
  javascript: 'JavaScript', jsx: 'JSX', typescript: 'TypeScript', tsx: 'TSX', json: 'JSON', yaml: 'YAML', toml: 'TOML',
  markdown: 'Markdown', python: 'Python', shell: 'Shell', go: 'Go', rust: 'Rust', html: 'HTML', css: 'CSS', xml: 'XML',
  sql: 'SQL', nginx: 'Nginx', ini: 'INI', dockerfile: 'Dockerfile', dotenv: '.env', lua: 'Lua', ruby: 'Ruby', perl: 'Perl',
  diff: 'Diff', text: '纯文本',
};

const byExtension: Record<string, EditorLanguage> = {
  js: 'javascript', mjs: 'javascript', cjs: 'javascript', jsx: 'jsx', ts: 'typescript', mts: 'typescript', cts: 'typescript', tsx: 'tsx',
  json: 'json', jsonc: 'json', json5: 'json', webmanifest: 'json', map: 'json', lock: 'text',
  yaml: 'yaml', yml: 'yaml', toml: 'toml', md: 'markdown', markdown: 'markdown', mdx: 'markdown',
  py: 'python', pyw: 'python', pyi: 'python', sh: 'shell', bash: 'shell', zsh: 'shell', ksh: 'shell', fish: 'shell',
  go: 'go', rs: 'rust', html: 'html', htm: 'html', xhtml: 'html', vue: 'html', svelte: 'html',
  css: 'css', scss: 'css', sass: 'css', less: 'css', xml: 'xml', svg: 'xml', plist: 'xml', xsd: 'xml', xsl: 'xml', csproj: 'xml',
  sql: 'sql', ini: 'ini', cfg: 'ini', cnf: 'ini', properties: 'ini', service: 'ini', socket: 'ini', timer: 'ini', desktop: 'ini',
  conf: 'ini', env: 'dotenv', dockerfile: 'dockerfile', lua: 'lua', rb: 'ruby', rake: 'ruby', gemspec: 'ruby',
  pl: 'perl', pm: 'perl', diff: 'diff', patch: 'diff',
};

const byName: Record<string, EditorLanguage> = {
  dockerfile: 'dockerfile', containerfile: 'dockerfile', '.env': 'dotenv', '.bashrc': 'shell', '.bash_profile': 'shell',
  '.bash_aliases': 'shell', '.bash_logout': 'shell', '.profile': 'shell', '.zshrc': 'shell', '.zprofile': 'shell', '.zshenv': 'shell',
  '.zlogin': 'shell', '.envrc': 'shell', gemfile: 'ruby', rakefile: 'ruby', vagrantfile: 'ruby', '.gitconfig': 'ini',
  '.editorconfig': 'ini', '.npmrc': 'ini', 'nginx.conf': 'nginx', '.babelrc': 'json', '.eslintrc': 'json', '.prettierrc': 'json',
  'go.mod': 'text', 'cargo.lock': 'toml', 'pipfile': 'toml',
};

export function fileName(path: string): string {
  const trimmed = path.length > 1 ? path.replace(/\/+$/u, '') : path;
  return trimmed.slice(trimmed.lastIndexOf('/') + 1) || trimmed;
}

/** The lower-cased extension without the dot; '' for none or for dotfiles like `.bashrc`. */
export function extension(name: string): string {
  const dot = name.lastIndexOf('.');
  return dot > 0 ? name.slice(dot + 1).toLowerCase() : '';
}

function fromShebang(firstLine: string): EditorLanguage | null {
  if (!firstLine.startsWith('#!')) return null;
  const line = firstLine.toLowerCase();
  if (/\b(ba|z|k|da)?sh\b/u.test(line)) return 'shell';
  if (line.includes('python')) return 'python';
  if (line.includes('node') || line.includes('deno') || line.includes('bun')) return 'javascript';
  if (line.includes('ruby')) return 'ruby';
  if (line.includes('perl')) return 'perl';
  if (line.includes('lua')) return 'lua';
  return null;
}

/** The language to highlight `path` with. `firstLine` (a shebang) helps files without an extension. */
export function detectLanguage(path: string, firstLine = ''): EditorLanguage {
  const name = fileName(path);
  const lower = name.toLowerCase();
  if (byName[lower]) return byName[lower];
  if (lower.startsWith('.env.') || lower.endsWith('.env')) return 'dotenv';
  if (lower.startsWith('dockerfile.') || lower.startsWith('containerfile.')) return 'dockerfile';
  const ext = extension(name);
  if (ext === 'conf' || ext === 'vhost' || ext === 'nginx') {
    if (ext === 'nginx' || /(^|\/)nginx(\/|$)|(^|\/)(sites|conf)-(enabled|available)(\/|$)|\/conf\.d\//u.test(path.toLowerCase()) || lower.startsWith('nginx')) return 'nginx';
  }
  if (ext && byExtension[ext]) return byExtension[ext];
  return fromShebang(firstLine) ?? 'text';
}

const binaryExtensions = new Set([
  'png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp', 'ico', 'icns', 'tif', 'tiff', 'heic', 'avif', 'psd',
  'mp3', 'mp4', 'm4a', 'm4v', 'mov', 'avi', 'mkv', 'wav', 'flac', 'ogg', 'webm', 'aac',
  'zip', 'gz', 'tgz', 'bz2', 'xz', 'zst', 'lz4', '7z', 'rar', 'tar', 'jar', 'war', 'deb', 'rpm', 'apk', 'dmg', 'iso', 'img', 'qcow2',
  'pdf', 'doc', 'docx', 'xls', 'xlsx', 'ppt', 'pptx', 'odt', 'ods', 'key', 'pages', 'numbers',
  'so', 'dylib', 'dll', 'exe', 'bin', 'o', 'a', 'class', 'pyc', 'pyo', 'wasm', 'node',
  'db', 'sqlite', 'sqlite3', 'mdb', 'rdb', 'ttf', 'otf', 'woff', 'woff2', 'eot', 'p12', 'pfx', 'der', 'jks', 'keystore', 'gpg',
]);

export interface EditableEntry { name: string; kind: 'dir' | 'file' | 'link' | 'other'; size?: number | null }

/** What double-clicking an entry does: folders open, likely text files open in the editor, the rest download. */
export function entryAction(entry: EditableEntry): 'open' | 'edit' | 'download' {
  if (entry.kind === 'dir') return 'open';
  if (entry.kind === 'other') return 'download';
  if (entry.size != null && entry.size > MAX_EDIT_BYTES) return 'download';
  return binaryExtensions.has(extension(entry.name)) ? 'download' : 'edit';
}

/** Whether the menu offers 编辑 for an entry (the backend still checks the content). */
export function canEdit(entry: EditableEntry): boolean {
  return entry.kind === 'file' || entry.kind === 'link' ? entry.size == null || entry.size <= MAX_EDIT_BYTES : false;
}

/** Errors after which downloading the file is the useful next step. */
export function suggestsDownload(error: unknown): boolean {
  return /二进制|UTF-8|超过 5 MB/u.test(String(error));
}

export function eolLabel(eol: LineEnding, mixed = false): string {
  const label = eol === 'crlf' ? 'CRLF' : 'LF';
  return mixed ? `${label}（原为混合）` : label;
}

export function encodingLabel(bom: boolean): string {
  return bom ? 'UTF-8 BOM' : 'UTF-8';
}

/** Tab titles: the file name, plus enough of the folder to tell same-named files apart. */
export function tabLabels(paths: string[]): string[] {
  const parts = paths.map(path => path.split('/').filter(Boolean));
  return parts.map((segments, index) => {
    const name = segments.at(-1) ?? paths[index];
    const twins = parts.filter((other, otherIndex) => otherIndex !== index && other.at(-1) === segments.at(-1));
    if (!twins.length) return name;
    // Walk up until this path's folder differs from every twin at that depth.
    for (let depth = 2; depth <= segments.length; depth++) {
      const folder = segments.at(-depth);
      if (twins.every(other => other.at(-depth) !== folder)) return `${name} — ${folder}`;
    }
    return `${name} — ${paths[index]}`;
  });
}

/** One line per host for the quit warning: `host: path`. */
export function unsavedSummary(files: { hostName: string; path: string }[]): string[] {
  return files.map(file => `${file.hostName}: ${file.path}`);
}

/** 第 x 行，第 y 列 from a 0-based offset in text with `\n` lines. */
export function cursorLabel(line: number, column: number): string {
  return `行 ${line}，列 ${column}`;
}
