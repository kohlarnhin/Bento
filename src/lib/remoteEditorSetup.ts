import { Compartment, EditorState, type Extension } from '@codemirror/state';
import {
  crosshairCursor, drawSelection, dropCursor, EditorView, highlightActiveLine, highlightActiveLineGutter, highlightSpecialChars,
  keymap, lineNumbers, rectangularSelection,
} from '@codemirror/view';
import { defaultKeymap, history, historyKeymap, indentWithTab } from '@codemirror/commands';
import { highlightSelectionMatches, search, searchKeymap } from '@codemirror/search';
import { bracketMatching, foldGutter, foldKeymap, indentOnInput, StreamLanguage, syntaxHighlighting, type StreamParser } from '@codemirror/language';
import { classHighlighter } from '@lezer/highlight';
import type { EditorLanguage } from './remoteEditor';

/** Fired on the editor DOM by ⌘S; the mounted editor component saves. */
export const SAVE_EVENT = 'bento-editor-save';

const phrases = {
  Find: '查找', Replace: '替换', next: '下一个', previous: '上一个', all: '全部', 'match case': '区分大小写', 'by word': '全词匹配',
  regexp: '正则', replace: '替换', 'replace all': '全部替换', close: '关闭', 'current match': '当前匹配', 'on line': '位于行',
  'replaced $ matches': '已替换 $ 处', 'replaced match on line $': '已替换第 $ 行的匹配', 'Go to line': '跳转到行', go: '跳转',
  'Fold line': '折叠', 'Unfold line': '展开', 'folded code': '已折叠的代码', unfold: '展开',
  'Control character': '控制字符',
};

export interface EditorCompartments { language: Compartment; readOnly: Compartment }

export function editorCompartments(): EditorCompartments {
  return { language: new Compartment(), readOnly: new Compartment() };
}

export function readOnlyExtension(readonly: boolean): Extension {
  return [EditorState.readOnly.of(readonly), EditorView.editable.of(true)];
}

export function createEditorState(text: string, readonly: boolean, compartments: EditorCompartments): EditorState {
  return EditorState.create({
    doc: text,
    extensions: [
      lineNumbers(), highlightActiveLineGutter(), highlightSpecialChars(), history(), foldGutter(), drawSelection(), dropCursor(),
      EditorState.allowMultipleSelections.of(true), indentOnInput(), syntaxHighlighting(classHighlighter), bracketMatching(),
      rectangularSelection(), crosshairCursor(), highlightActiveLine(), highlightSelectionMatches(),
      search({ top: true }),
      keymap.of([
        { key: 'Mod-s', preventDefault: true, run: view => { view.dom.dispatchEvent(new CustomEvent(SAVE_EVENT, { bubbles: true })); return true; } },
        ...defaultKeymap, ...searchKeymap, ...historyKeymap, ...foldKeymap, indentWithTab,
      ]),
      EditorState.phrases.of(phrases),
      EditorState.tabSize.of(4),
      compartments.language.of([]),
      compartments.readOnly.of(readOnlyExtension(readonly)),
    ],
  });
}

const legacy = (parser: StreamParser<unknown>) => StreamLanguage.define(parser);

/** Loads a language on demand so the editor's main chunk stays small. */
export async function loadLanguage(language: EditorLanguage): Promise<Extension> {
  switch (language) {
    case 'javascript': case 'jsx': case 'typescript': case 'tsx': {
      const { javascript } = await import('@codemirror/lang-javascript');
      return javascript({ jsx: language === 'jsx' || language === 'tsx', typescript: language === 'typescript' || language === 'tsx' });
    }
    case 'json': return (await import('@codemirror/lang-json')).json();
    case 'yaml': return (await import('@codemirror/lang-yaml')).yaml();
    case 'markdown': return (await import('@codemirror/lang-markdown')).markdown();
    case 'python': return (await import('@codemirror/lang-python')).python();
    case 'go': return (await import('@codemirror/lang-go')).go();
    case 'rust': return (await import('@codemirror/lang-rust')).rust();
    case 'html': return (await import('@codemirror/lang-html')).html();
    case 'css': return (await import('@codemirror/lang-css')).css();
    case 'xml': return (await import('@codemirror/lang-xml')).xml();
    case 'sql': return (await import('@codemirror/lang-sql')).sql();
    case 'toml': return legacy((await import('@codemirror/legacy-modes/mode/toml')).toml);
    case 'shell': return legacy((await import('@codemirror/legacy-modes/mode/shell')).shell);
    case 'nginx': return legacy((await import('@codemirror/legacy-modes/mode/nginx')).nginx);
    case 'ini': case 'dotenv': return legacy((await import('@codemirror/legacy-modes/mode/properties')).properties);
    case 'dockerfile': return legacy((await import('@codemirror/legacy-modes/mode/dockerfile')).dockerFile);
    case 'lua': return legacy((await import('@codemirror/legacy-modes/mode/lua')).lua);
    case 'ruby': return legacy((await import('@codemirror/legacy-modes/mode/ruby')).ruby);
    case 'perl': return legacy((await import('@codemirror/legacy-modes/mode/perl')).perl);
    case 'diff': return legacy((await import('@codemirror/legacy-modes/mode/diff')).diff);
    case 'text': return [];
  }
}
