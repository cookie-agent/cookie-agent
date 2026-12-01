// The one module cookie's page calls for CodeMirror 6
// (docs/site/specs/file-browsing.md section 7.6.1): an editor in an
// element, its text, its language and theme, and what it reports. The
// page never touches CodeMirror's API directly.

import { EditorState, Compartment, Prec } from "@codemirror/state";
import {
  EditorView,
  keymap,
  lineNumbers,
  highlightActiveLine,
  highlightActiveLineGutter,
  highlightSpecialChars,
  drawSelection,
  dropCursor,
  rectangularSelection,
  crosshairCursor,
  placeholder,
} from "@codemirror/view";
import { defaultKeymap, history, historyKeymap, indentWithTab } from "@codemirror/commands";
import {
  indentUnit,
  indentOnInput,
  bracketMatching,
  foldGutter,
  foldKeymap,
  syntaxHighlighting,
  defaultHighlightStyle,
  StreamLanguage,
} from "@codemirror/language";
import { search, searchKeymap, highlightSelectionMatches, openSearchPanel } from "@codemirror/search";
import { closeBrackets, closeBracketsKeymap } from "@codemirror/autocomplete";
import { oneDarkHighlightStyle } from "@codemirror/theme-one-dark";
import { javascript } from "@codemirror/lang-javascript";
import { python } from "@codemirror/lang-python";
import { rust } from "@codemirror/lang-rust";
import { json } from "@codemirror/lang-json";
import { markdown } from "@codemirror/lang-markdown";
import { html } from "@codemirror/lang-html";
import { css } from "@codemirror/lang-css";
import { cpp } from "@codemirror/lang-cpp";
import { java } from "@codemirror/lang-java";
import { go } from "@codemirror/lang-go";
import { sql } from "@codemirror/lang-sql";
import { xml } from "@codemirror/lang-xml";
import { yaml } from "@codemirror/lang-yaml";
import { shell } from "@codemirror/legacy-modes/mode/shell";
import { toml } from "@codemirror/legacy-modes/mode/toml";

// A language by a file's extension or a name.
function languageOf(name) {
  switch ((name || "").toLowerCase()) {
    case "js": case "mjs": case "cjs": case "javascript": return javascript();
    case "jsx": return javascript({ jsx: true });
    case "ts": case "typescript": return javascript({ typescript: true });
    case "tsx": return javascript({ typescript: true, jsx: true });
    case "py": case "python": return python();
    case "rs": case "rust": return rust();
    case "json": case "jsonl": case "json5": return json();
    case "md": case "markdown": return markdown();
    case "html": case "htm": return html();
    case "css": case "scss": return css();
    case "c": case "h": case "cc": case "cpp": case "hpp": case "cu": case "cxx": return cpp();
    case "java": case "kt": return java();
    case "go": return go();
    case "sql": return sql();
    case "xml": case "svg": return xml();
    case "yaml": case "yml": return yaml();
    case "sh": case "bash": case "zsh": case "sub": case "slurm": case "shell": return StreamLanguage.define(shell);
    case "toml": return StreamLanguage.define(toml);
    default: return [];
  }
}

// The file's own indentation: a tab when its indented lines start with
// one, else the smallest run of spaces they start with.
function indentOf(text) {
  let tabs = 0, spaced = 0, smallest = 0;
  for (const line of text.split("\n", 2000)) {
    if (line.startsWith("\t")) tabs++;
    else {
      const spaces = line.length - line.trimStart().length;
      if (spaces > 0 && line.trim()) {
        spaced++;
        if (!smallest || spaces < smallest) smallest = spaces;
      }
    }
  }
  if (tabs > spaced) return "\t";
  return " ".repeat(smallest >= 2 && smallest <= 8 ? smallest : 4);
}

// The page's colours, through its CSS variables, so light and dark follow
// the page.
const pageTheme = EditorView.theme({
  "&": { color: "var(--color-fg)", backgroundColor: "var(--color-surface)", height: "100%", fontSize: "0.8125rem" },
  ".cm-scroller": { fontFamily: "var(--font-mono, ui-monospace, monospace)", lineHeight: "1.55" },
  ".cm-content": { caretColor: "var(--color-accent)" },
  ".cm-cursor, .cm-dropCursor": { borderLeftColor: "var(--color-accent)" },
  "&.cm-focused .cm-selectionBackground, .cm-selectionBackground, ::selection": { backgroundColor: "var(--color-accent-soft)" },
  ".cm-gutters": { backgroundColor: "var(--color-surface)", color: "var(--color-faint, var(--color-muted))", borderRight: "1px solid var(--color-line)" },
  ".cm-activeLine": { backgroundColor: "var(--color-hover)" },
  ".cm-activeLineGutter": { backgroundColor: "var(--color-hover)" },
  ".cm-panels": { backgroundColor: "var(--color-raised)", color: "var(--color-fg)" },
  ".cm-panels.cm-panels-top": { borderBottom: "1px solid var(--color-line)" },
  ".cm-panels.cm-panels-bottom": { borderTop: "1px solid var(--color-line)" },
  ".cm-searchMatch": { backgroundColor: "var(--color-warn-soft)" },
  ".cm-searchMatch.cm-searchMatch-selected": { backgroundColor: "var(--color-accent-soft)" },
  ".cm-textfield, .cm-button": { backgroundColor: "var(--color-surface)", color: "var(--color-fg)", border: "1px solid var(--color-line-2)", borderRadius: "6px" },
  ".cm-matchingBracket": { backgroundColor: "var(--color-accent-soft)", outline: "none" },
});

// Creates an editor in `parent` holding `text`. `options`: `language` (an
// extension or a name), `readOnly`, `onChange(text)`, `onSave()`,
// `lineNumbers` (default true), `placeholder`, and `prose` (the page's own
// font, for a prompt). Its colours follow the page's theme.
// Returns a handle for the other calls.
export function create(parent, text, options = {}) {
  const language = new Compartment();
  const colours = new Compartment();
  const editable = new Compartment();
  const save = options.onSave;
  const extensions = [
    options.lineNumbers === false ? [] : [lineNumbers(), highlightActiveLineGutter(), foldGutter()],
    highlightSpecialChars(),
    history(),
    drawSelection(),
    dropCursor(),
    EditorState.allowMultipleSelections.of(true),
    indentOnInput(),
    bracketMatching(),
    closeBrackets(),
    rectangularSelection(),
    crosshairCursor(),
    highlightActiveLine(),
    highlightSelectionMatches(),
    search({ top: true }),
    indentUnit.of(indentOf(text)),
    EditorState.tabSize.of(4),
    keymap.of([
      { key: "Mod-s", run: () => { if (save) save(); return true; }, preventDefault: true },
      { key: "Mod-h", run: openSearchPanel, preventDefault: true },
      ...closeBracketsKeymap,
      ...defaultKeymap,
      ...searchKeymap,
      ...historyKeymap,
      ...foldKeymap,
      indentWithTab,
    ]),
    pageTheme,
    options.prose ? Prec.highest(EditorView.theme({ ".cm-scroller": { fontFamily: "var(--font-sans, inherit)", fontSize: "0.875rem" } })) : [],
    options.placeholder ? placeholder(options.placeholder) : [],
    colours.of(highlighting(document.documentElement.classList.contains("dark"))),
    language.of(languageOf(options.language)),
    editable.of(EditorState.readOnly.of(!!options.readOnly)),
    EditorView.lineWrapping,
    EditorView.updateListener.of((update) => {
      if (update.docChanged && options.onChange) options.onChange(update.state.doc.toString());
    }),
  ];
  const view = new EditorView({ parent, state: EditorState.create({ doc: text, extensions }) });
  // The page's theme: the `dark` class of its root, followed as it
  // changes.
  const root = document.documentElement;
  const follow = new MutationObserver(() => {
    view.dispatch({ effects: colours.reconfigure(highlighting(root.classList.contains("dark"))) });
  });
  follow.observe(root, { attributes: true, attributeFilter: ["class"] });
  return { view, language, colours, editable, follow };
}

function highlighting(dark) {
  return syntaxHighlighting(dark ? oneDarkHighlightStyle : defaultHighlightStyle, { fallback: true });
}

export function getText(handle) {
  return handle.view.state.doc.toString();
}

// Replaces the whole text, keeping the history.
export function setText(handle, text) {
  const view = handle.view;
  if (view.state.doc.toString() === text) return;
  view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text } });
}

export function setLanguage(handle, name) {
  handle.view.dispatch({ effects: handle.language.reconfigure(languageOf(name)) });
}

export function setReadOnly(handle, readOnly) {
  handle.view.dispatch({ effects: handle.editable.reconfigure(EditorState.readOnly.of(!!readOnly)) });
}

export function focus(handle) {
  handle.view.focus();
}

export function destroy(handle) {
  handle.follow.disconnect();
  handle.view.destroy();
}
