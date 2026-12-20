import type { ReactCodeMirrorProps, EditorView } from "@uiw/react-codemirror";
import { Braces, CheckCircle2, Code2, Undo2, WrapText } from "lucide-react";
import { Suspense, useRef, useState, type ComponentType } from "react";
import { useLang } from "../i18n";
import { formatSource } from "./editDialogFormat";

export type EditorProps = Pick<ReactCodeMirrorProps, "value" | "onChange" | "theme" | "onCreateEditor" | "onUpdate">;

interface SourceProps {
  Editor: ComponentType<EditorProps>;
  kind: "template" | "script";
  value: string;
  onChange: (next: string) => void;
  theme: EditorProps["theme"];
  validate: () => void;
  validating: boolean;
}

export function EditDialogSource({ Editor, kind, value, onChange, theme, validate, validating }: SourceProps) {
  const { lang, t } = useLang();
  const zh = lang === "zh";
  const template = kind === "template";
  const title = t(template ? "edit.templateJson" : "edit.scriptCode");
  const formatLabel = zh ? "格式化" : "Format";
  const undoLabel = zh ? "撤销格式化" : "Undo formatting";
  const [status, setStatus] = useState("");
  const [invalid, setInvalid] = useState(false);
  const [caret, setCaret] = useState({ row: 1, col: 1 });
  const [ready, setReady] = useState(false);
  const [pending, setPending] = useState(false);
  const [undo, setUndo] = useState<{ text: string; cursor: number } | null>(null);
  const editor = useRef<EditorView | null>(null);
  const reset = () => { setUndo(null); setStatus(""); setInvalid(false); };

  const replace = (view: EditorView, text: string, cursor: number) => {
    view.dispatch({
      changes: { from: 0, to: view.state.doc.length, insert: text },
      selection: { anchor: cursor }, scrollIntoView: true,
    });
    view.focus();
  };

  async function format() {
    const view = editor.current;
    if (!view || pending) return;
    const { doc, selection } = view.state;
    const cursor = selection.main.head;
    setPending(true);
    try {
      const next = await formatSource(doc.toString(), kind, cursor);
      // 按需块加载期间可能切换预设、继续输入或离开编辑器。
      if (!view.dom.isConnected || doc !== view.state.doc) return;
      setInvalid(false);
      if (next.text === doc.toString()) {
        setStatus(zh ? "格式已规范" : "Already formatted");
      } else {
        replace(view, next.text, next.cursor);
        setUndo({ text: doc.toString(), cursor });
        setStatus(zh ? "已格式化" : "Formatted");
      }
    } catch (error) {
      if (!view.dom.isConnected || doc !== view.state.doc) return;
      const loc = (error as { loc?: { start?: { line: number; column: number } } }).loc?.start;
      const offset = Number((error as Error).message?.match(/position (\d+)/)?.[1]);
      const line = loc ? doc.line(Math.min(doc.lines, Math.max(1, loc.line))) : null;
      const at = line && loc ? Math.min(line.to, line.from + Math.max(0, loc.column - 1))
        : Number.isFinite(offset) ? Math.min(offset, doc.length) : null;
      if (at != null) view.dispatch({ selection: { anchor: at }, scrollIntoView: true });
      view.focus();
      setStatus(zh ? "无法格式化，未修改源码" : "Cannot format. Source unchanged.");
      setInvalid(true);
    } finally {
      setPending(false);
    }
  }

  return <div className="qt-source-field">
    <span className="qt-field-label">{title}</span>
    <div className="qt-code-editor" onKeyDown={event => {
      if (event.altKey && event.shiftKey && event.code === "KeyF") {
        event.preventDefault();
        void format();
      }
    }}>
      <div className="qt-source-bar">
        {template ? <Braces size={15} aria-hidden /> : <Code2 size={15} aria-hidden />}
        <strong>{template ? "JSON" : "JavaScript"}</strong>
        <button type="button" onClick={() => void format()} disabled={!ready || pending} aria-keyshortcuts="Alt+Shift+F">
          <WrapText size={15} aria-hidden />{formatLabel}
        </button>
        <button type="button" onClick={validate} disabled={validating}>
          <CheckCircle2 size={15} aria-hidden />{t("edit.validate")}
        </button>
      </div>
      <Suspense fallback={<div className="qt-source-loading">{t("app.loading")}</div>}>
        <Editor theme={theme} value={value}
          onCreateEditor={view => {
            editor.current = view;
            setReady(true);
            view.contentDOM.setAttribute("aria-label", title);
          }}
          onChange={next => { reset(); onChange(next); }}
          onUpdate={update => {
            if (!update.selectionSet && !update.docChanged) return;
            if (update.docChanged && !update.transactions.some(tr => tr.isUserEvent("input")) &&
              update.state.doc.toString() === value) reset();
            const cursor = update.state.selection.main.head;
            const line = update.state.doc.lineAt(cursor);
            setCaret({ row: line.number, col: cursor - line.from + 1 });
          }}
        />
      </Suspense>
      <div className="qt-source-status">
        <span role="status" className={invalid ? "qt-text-danger" : ""}>
          {status || (zh ? "缩进：2 空格" : "Spaces: 2")}
        </span>
        {undo && <button type="button" aria-label={undoLabel} onClick={() => {
          if (!editor.current) return;
          replace(editor.current, undo.text, undo.cursor);
          setStatus(zh ? "已撤销格式化" : "Formatting undone");
          setUndo(null);
        }}><Undo2 size={14} aria-hidden />{zh ? "撤销" : "Undo"}</button>}
        <span>{zh ? `行 ${caret.row} · 列 ${caret.col}` : `Ln ${caret.row} · Col ${caret.col}`}</span>
      </div>
    </div>
  </div>;
}
