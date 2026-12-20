import { Check, X, type LucideIcon } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, type ButtonHTMLAttributes, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { parseInlineMd } from "./inlineMd";
import { shouldCloseDialogOnPop } from "../runtimeView";

export type ButtonVariant = "primary" | "secondary" | "ghost" | "danger";

export function Button({
  variant = "secondary",
  icon: Icon,
  children,
  className = "",
  ...props
}: ButtonHTMLAttributes<HTMLButtonElement> & {
  variant?: ButtonVariant;
  icon?: LucideIcon;
}) {
  return (
    <button className={`qt-btn qt-btn-${variant} ${className}`} {...props}>
      {Icon && <Icon size={16} aria-hidden="true" />}
      {children}
    </button>
  );
}

export function IconButton({
  label,
  icon: Icon,
  danger = false,
  className = "",
  children,
  ...props
}: ButtonHTMLAttributes<HTMLButtonElement> & {
  label: string;
  icon?: LucideIcon;
  danger?: boolean;
}) {
  return (
    <button
      aria-label={label}
      data-tooltip={label}
      className={`qt-icon-btn ${danger ? "qt-icon-btn-danger" : ""} ${className}`}
      {...props}
    >
      {Icon ? <Icon size={16} aria-hidden="true" /> : children}
    </button>
  );
}

export function Badge({
  tone = "neutral",
  dot = false,
  children,
}: {
  tone?: "neutral" | "accent" | "success" | "warning" | "danger";
  dot?: boolean;
  children: ReactNode;
}) {
  return (
    <span className={`qt-badge qt-badge-${tone}`}>
      {dot && <span className="qt-badge-dot" />}
      {children}
    </span>
  );
}

export function SegmentedControl<T extends string>({
  value,
  options,
  onChange,
  compact = false,
  className = "",
  ariaLabel,
}: {
  value: T;
  options: Array<{ value: T; label: string }>;
  onChange: (value: T) => void;
  compact?: boolean;
  className?: string;
  ariaLabel?: string;
}) {
  return (
    <div
      className={`qt-segmented ${compact ? "qt-segmented-compact" : ""} ${className}`.trim()}
      role={ariaLabel ? "group" : undefined}
      aria-label={ariaLabel}
    >
      {options.map((option) => (
        <button
          key={option.value}
          type="button"
          aria-pressed={value === option.value}
          onClick={() => onChange(option.value)}
        >
          {option.label}
        </button>
      ))}
    </div>
  );
}

export function Switch({
  checked,
  onChange,
  label,
  disabled,
}: {
  checked: boolean;
  onChange: (checked: boolean) => void;
  label: string;
  disabled?: boolean;
}) {
  return (
    <label className="qt-switch">
      <span className="sr-only">{label}</span>
      <input
        type="checkbox"
        checked={checked}
        disabled={disabled}
        onChange={(event) => onChange(event.target.checked)}
      />
      <span className="qt-switch-track" />
    </label>
  );
}

export function Tooltip({
  text,
  multiline = false,
  children,
}: {
  text: string;
  /** 长文本（错误详情、多句解释）：气泡允许换行并放宽限宽，见样式规范 T-001 */
  multiline?: boolean;
  children: ReactNode;
}) {
  return (
    <span
      className={`qt-tooltip-anchor ${multiline ? "is-multiline" : ""}`}
      data-tooltip={text}
      aria-label={text}
    >
      {children}
    </span>
  );
}

/** 把含 `**粗体**` 与 `` `代码` `` 标记的字典文案渲染为富文本（解析见 inlineMd.ts）。 */
export function InlineMd({ text }: { text: string }) {
  return (
    <>
      {parseInlineMd(text).map((token, i) =>
        token.kind === "strong" ? (
          <strong key={i}>{token.text}</strong>
        ) : token.kind === "code" ? (
          <code key={i}>{token.text}</code>
        ) : (
          <span key={i}>{token.text}</span>
        ),
      )}
    </>
  );
}

export function DropdownMenu({
  open,
  onClose,
  children,
  className = "",
}: {
  open: boolean;
  onClose: () => void;
  children: ReactNode;
  className?: string;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const close = (event: MouseEvent) => {
      if (ref.current && !ref.current.contains(event.target as Node)) onClose();
    };
    document.addEventListener("mousedown", close);
    return () => document.removeEventListener("mousedown", close);
  }, [open, onClose]);
  if (!open) return null;
  return (
    <div ref={ref} className={`qt-dropdown ${className}`}>
      {children}
    </div>
  );
}

export function MenuItem({
  checked,
  icon: Icon,
  children,
  onClick,
}: {
  checked?: boolean;
  icon?: LucideIcon;
  children: ReactNode;
  onClick: () => void;
}) {
  return (
    <button type="button" className="qt-menu-item" onClick={onClick}>
      <span className="qt-menu-item-main">
        {Icon && <Icon size={15} aria-hidden="true" />}
        {children}
      </span>
      <span className="qt-menu-check">{checked && <Check size={14} aria-hidden="true" />}</span>
    </button>
  );
}

function topDialog() {
  const layers = document.querySelectorAll(".qt-dialog[role=dialog]");
  return layers[layers.length - 1];
}

type DialogFrameProps = {
  title: string;
  description?: string;
  /** 返回 false 表示草稿正在确认或仍在提交，原窗口继续留在返回栈。 */
  onClose: () => void | false;
  children: ReactNode;
  size?: "sm" | "md" | "lg";
  closeLabel?: string;
  className?: string;
  backdropClassName?: string;
  closeOnBackdrop?: boolean;
};

export function DialogBody({ children, footer }: { children: ReactNode; footer?: ReactNode }) {
  return <>
    <div className="qt-dialog-body">{children}</div>
    {footer != null && <footer className="qt-dialog-footer">{footer}</footer>}
  </>;
}

export function DialogShell({ children, footer, ...frame }: DialogFrameProps & { footer: ReactNode }) {
  return <DialogFrame {...frame}><DialogBody footer={footer}>{children}</DialogBody></DialogFrame>;
}

// 一次提交可能同时卸载确认框和其父编辑页。只归还连续、已卸载且由本组件压入的栈顶层。
const leavingDialogs = new Map<string, { node: HTMLElement; parent?: string }>();

function returnDialogHistory() {
  let id = window.history.state?.qtDialogId;
  let depth = 0;
  while (typeof id === "string") {
    const frame = leavingDialogs.get(id);
    if (!frame || frame.node.isConnected) break;
    leavingDialogs.delete(id);
    id = frame.parent;
    depth++;
  }
  leavingDialogs.clear();
  if (depth) window.history.go(-depth);
}

/** 遮罩、焦点、返回历史和关闭入口同生共灭；懒加载只替换 children。 */
export function DialogFrame({
  title, description, onClose, children, size = "md", closeLabel = "Close",
  className = "", backdropClassName = "", closeOnBackdrop = false,
}: DialogFrameProps) {
  const dialogRef = useRef<HTMLElement>(null);
  const onCloseRef = useRef(onClose);
  const parentId = useRef<string>();
  const historyIdRef = useRef(`qt-dialog-${crypto.randomUUID()}`);
  useLayoutEffect(() => {
    onCloseRef.current = onClose;
  }, [onClose]);
  useLayoutEffect(() => {
    if (!document.body.classList.contains("qt-mobile-runtime")) return;
    const dialog = dialogRef.current;
    const dialogId = historyIdRef.current;
    const previous =
      typeof window.history.state === "object" && window.history.state != null
        ? window.history.state
        : {};
    if (previous.qtDialogId !== dialogId) {
      // 同一提交内从添加页切到管理页：原弹窗已经卸载，复用它的历史层。
      const replaced = leavingDialogs.get(previous.qtDialogId);
      if (replaced && !replaced.node.isConnected) {
        parentId.current = replaced.parent;
        leavingDialogs.delete(previous.qtDialogId);
        window.history.replaceState({ ...previous, qtDialogId: dialogId }, "");
      } else {
        parentId.current = previous.qtDialogId;
        window.history.pushState({ ...previous, qtDialogId: dialogId }, "");
      }
    }
    const parent = parentId.current;
    const onPopState = (event: PopStateEvent) => {
      const nextDialogId =
        typeof event.state?.qtDialogId === "string" ? event.state.qtDialogId : null;
      if (topDialog() !== dialog || !shouldCloseDialogOnPop(dialogId, nextDialogId)) return;
      if (onCloseRef.current() === false && dialog?.isConnected) {
        // 在下一层确认框挂载前，补回被系统返回弹出的编辑层。
        window.history.pushState({ ...previous, qtDialogId: dialogId }, "");
      }
    };
    window.addEventListener("popstate", onPopState);
    return () => {
      window.removeEventListener("popstate", onPopState);
      // StrictMode 会重演 effect，但不会移除 DOM。只在真正关窗后归还这一层。
      if (dialog) {
        if (!leavingDialogs.size) queueMicrotask(returnDialogHistory);
        leavingDialogs.set(dialogId, {node: dialog, parent});
      }
    };
  }, []);
  useLayoutEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    const previouslyFocused = document.activeElement as HTMLElement | null;
    const focusableSelector = [
      "button:not([disabled])",
      "input:not([disabled])",
      "select:not([disabled])",
      "textarea:not([disabled])",
      "a[href]",
      "[tabindex]:not([tabindex='-1'])",
    ].join(",");
    const focusable = () =>
      Array.from(dialog.querySelectorAll<HTMLElement>(focusableSelector)).filter(
        (element) => !element.hidden && element.getAttribute("aria-hidden") !== "true",
      );
    (focusable()[0] ?? dialog).focus();

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || topDialog() !== dialog) return;
      if (event.key === "Escape") {
        event.preventDefault();
        onCloseRef.current();
        return;
      }
      if (event.key !== "Tab") return;
      const items = focusable();
      if (items.length === 0) {
        event.preventDefault();
        dialog.focus();
        return;
      }
      const first = items[0];
      const last = items[items.length - 1];
      if (!dialog.contains(document.activeElement)) {
        event.preventDefault();
        (event.shiftKey ? last : first).focus();
      } else if (event.shiftKey && document.activeElement === first) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first.focus();
      }
    };
    // 重试时当前按钮可能卸载、焦点回到 body。只由最上层接管 Esc/Tab。
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("keydown", onKeyDown);
      previouslyFocused?.focus();
    };
  }, []);

  return createPortal(
    <div
      className={`qt-dialog-backdrop ${backdropClassName}`}
      onClick={(event) => {
        if (closeOnBackdrop && event.target === event.currentTarget) onClose();
      }}
    >
      <section
        ref={dialogRef}
        className={`qt-dialog qt-dialog-${size} ${className}`}
        role="dialog"
        aria-modal="true"
        aria-label={title}
        tabIndex={-1}
      >
        <header className="qt-dialog-header">
          <div>
            <h2>{title}</h2>
            {description && <p>{description}</p>}
          </div>
          <IconButton icon={X} label={closeLabel} onClick={onClose} />
        </header>
        {children}
      </section>
    </div>,
    document.body,
  );
}

export function ConfirmDialog({
  open,
  title,
  message,
  confirmLabel,
  cancelLabel,
  pending,
  onConfirm,
  onClose,
}: {
  open: boolean;
  title: string;
  message: string;
  confirmLabel: string;
  cancelLabel: string;
  pending?: boolean;
  onConfirm: () => void;
  onClose: () => void;
}) {
  if (!open) return null;
  return (
    <DialogShell
      title={title}
      onClose={onClose}
      size="sm"
      closeLabel={cancelLabel}
      footer={
        <>
          <Button onClick={onClose}>{cancelLabel}</Button>
          <Button variant="danger" disabled={pending} onClick={onConfirm}>
            {confirmLabel}
          </Button>
        </>
      }
    >
      <p className="qt-confirm-message">{message}</p>
    </DialogShell>
  );
}

export function GithubMark({ size = 16 }: { size?: number }) {
  return (
    <svg viewBox="0 0 16 16" width={size} height={size} fill="currentColor" aria-hidden="true">
      <path d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27s1.36.09 2 .27c1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.01 8.01 0 0 0 16 8c0-4.42-3.58-8-8-8z" />
    </svg>
  );
}

export function SettingRow({
  title,
  badge,
  description,
  className = "",
  children,
}: {
  title: string;
  badge?: ReactNode;
  description: string;
  className?: string;
  children: ReactNode;
}) {
  return (
    <div className={`qt-setting-row ${className}`.trim()}>
      <div>
        {badge ? (
          <div className="qt-setting-title-row">
            <h3>{title}</h3>
            {badge}
          </div>
        ) : (
          <h3>{title}</h3>
        )}
        <p>{description}</p>
      </div>
      <div className="qt-setting-control">{children}</div>
    </div>
  );
}
