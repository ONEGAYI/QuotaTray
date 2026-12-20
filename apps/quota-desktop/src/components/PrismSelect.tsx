import { Check, CircleDot } from "lucide-react";
import { forwardRef, useEffect, useId, useImperativeHandle, useLayoutEffect, useRef, useState, type CSSProperties, type SelectHTMLAttributes } from "react";
import { createPortal } from "react-dom";
import "../forms.css";

type Props = SelectHTMLAttributes<HTMLSelectElement>;

const enabled = (o: HTMLOptionElement) => !o.hidden && !o.matches(":disabled");

function optionData(o: HTMLOptionElement) {
  return { label: o.label, value: o.value, disabled: !enabled(o), selected: o.selected, hidden: o.hidden };
}

function placement(select: HTMLSelectElement): CSSProperties {
  const rect = select.getBoundingClientRect();
  const below = innerHeight - rect.bottom - 16;
  const above = rect.top - 16;
  const up = below < 240 && above > below;
  const width = Math.min(innerWidth - 20, Math.max(202, rect.width));
  return {
    width,
    left: Math.max(10, Math.min(rect.left, innerWidth - width - 10)),
    ...(up ? { bottom: innerHeight - rect.top + 6 } : { top: rect.bottom + 6 }),
    maxHeight: Math.min(360, up ? above : below),
    transformOrigin: up ? "center bottom" : "center top",
  };
}

// 让 select 本身负责表单、可访问名称、ref、受控回写和事件，只替换系统展开层。
export const PrismSelect = forwardRef<HTMLSelectElement, Props>(function PrismSelect({
  className, children, onKeyDown, onMouseDown, onClick, onBlur, ...props
}, ref) {
  const id = useId();
  const input = useRef<HTMLSelectElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  useImperativeHandle(ref, () => input.current!, []);
  const [active, setActive] = useState<number | null>(null);
  const open = active !== null && !props.disabled;
  const [position, setPosition] = useState<CSSProperties>({});
  const [options, setOptions] = useState<ReturnType<typeof optionData>[]>([]);
  const search = useRef({ text: "", time: 0 });
  const sheet = open && document.body.classList.contains("qt-mobile-runtime");
  const dismiss = () => setActive(null);

  function show() {
    const el = input.current!;
    const items = Array.from(el.options);
    if (!items.some(enabled) || el.matches(":disabled")) return;
    el.focus({ preventScroll: true });
    setPosition(placement(el));
    setOptions(items.map(optionData));
    setActive(items[el.selectedIndex] && enabled(items[el.selectedIndex]) ? el.selectedIndex : items.findIndex(enabled));
  }

  function choose(index: number) {
    const el = input.current!;
    if (!el.options[index] || !enabled(el.options[index])) return;
    dismiss();
    el.focus({ preventScroll: true });
    if (el.selectedIndex === index) return;
    el.selectedIndex = index;
    el.dispatchEvent(new Event("input", { bubbles: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  }

  // 父级时钟/查询刷新会重建 React children，只有实际选项变化才关闭菜单。
  useEffect(() => {
    if (!open) return;
    const latest = Array.from(input.current!.options, optionData);
    if (latest.length !== options.length || latest.some((item, i) => {
      const old = options[i];
      return old.value !== item.value || old.label !== item.label || old.disabled !== item.disabled ||
        old.hidden !== item.hidden || old.selected !== item.selected;
    })) dismiss();
  }, [children, options, open, props.value]);
  useEffect(() => { if (props.disabled) dismiss(); }, [props.disabled]);
  useLayoutEffect(() => {
    if (open) document.getElementById(id + active)?.scrollIntoView?.({ block: "nearest" });
  }, [open, active, id]);

  useEffect(() => {
    if (!open) return;
    const el = input.current!;
    const outside = (event: Event) => {
      if (event.target === panel.current?.parentElement) return;
      if (event.target !== el && !panel.current?.contains(event.target as Node)) dismiss();
    };
    const measure = () => setPosition(placement(el));
    window.addEventListener("resize", measure);
    document.addEventListener("pointerdown", outside, true);
    document.addEventListener("scroll", outside, true);
    return () => {
      window.removeEventListener("resize", measure);
      document.removeEventListener("pointerdown", outside, true);
      document.removeEventListener("scroll", outside, true);
    };
  }, [open]);

  useEffect(() => {
    if (!sheet) return;
    const history = window.history;
    const token = crypto.randomUUID();
    history.pushState({ ...history.state, qtSelect: token }, "");
    window.addEventListener("popstate", dismiss);
    return () => {
      window.removeEventListener("popstate", dismiss);
      if (history.state?.qtSelect === token) history.back();
    };
  }, [sheet]);

  const el = input.current;
  const label = el?.labels?.[0];
  const caption = props["aria-label"] || label?.querySelector("span")?.textContent || label?.firstChild?.textContent?.trim();
  return <>
    <select
      {...props}
      ref={input}
      className={`qt-prism-select ${className ?? "qt-select"}`}
      aria-expanded={open}
      aria-haspopup="listbox"
      aria-controls={open ? id : undefined}
      aria-activedescendant={open ? id + active : undefined}
      onMouseDown={event => {
        onMouseDown?.(event);
        if (event.button === 0 && !event.defaultPrevented) {
          event.preventDefault();
          event.currentTarget.focus({ preventScroll: true });
        }
      }}
      onClick={event => {
        onClick?.(event);
        if (event.defaultPrevented) return;
        event.preventDefault();
        if (open) dismiss(); else show();
      }}
      onBlur={event => { onBlur?.(event); dismiss(); }}
      onKeyDown={event => {
        onKeyDown?.(event);
        if (event.defaultPrevented || event.nativeEvent.isComposing) return;
        const { key } = event;
        if (key === "Tab") { dismiss(); return; }
        if (key === "Escape" && !open) return;
        const items = Array.from(event.currentTarget.options).filter(enabled);
        if (!items.length) return;
        const current = items.findIndex(o => o.index === (active ?? event.currentTarget.selectedIndex));
        const typing = key.length === 1 && key !== " " && !event.ctrlKey && !event.metaKey && !event.altKey;
        if (!typing && !["ArrowDown", "ArrowUp", "Home", "End", "Enter", " ", "Escape", "F4"].includes(key)) return;
        event.preventDefault();
        event.stopPropagation();
        if (key === "Escape") return dismiss();
        if (!open) show();
        if (typing) {
          const now = Date.now();
          const text = (now - search.current.time < 650 ? search.current.text : "") + key.toLowerCase();
          search.current = { text, time: now };
          const match = items.find(o => o.label.toLowerCase().startsWith(text));
          if (match) setActive(match.index);
        } else if (key === "Home") setActive(items[0].index);
        else if (key === "End") setActive(items[items.length - 1].index);
        else if (open && (key === " " || key === "Enter")) choose(active);
        else if (open && key === "F4") dismiss();
        else if (open) setActive(items[(current + (key === "ArrowUp" ? -1 : 1) + items.length) % items.length].index);
      }}
    >{children}</select>
    {open && createPortal(
      <div className={sheet ? "qt-prism-layer qt-prism-sheet" : "qt-prism-layer"}
        onMouseDown={event => { event.preventDefault(); event.stopPropagation(); }}
        onClick={event => { event.preventDefault(); event.stopPropagation(); if (event.target === event.currentTarget) dismiss(); }}>
        <div ref={panel} className="qt-prism-box" style={sheet ? undefined : position}>
          {caption && <strong>{caption}</strong>}
          <div role="listbox" id={id} aria-label={caption ?? undefined}>
            {options.map((o, i) => !o.hidden && (
              <div key={i} id={id + i} role="option" aria-selected={o.selected} aria-disabled={o.disabled}
                className={active === i ? "is-hot" : ""}
                onPointerMove={event => { if (event.pointerType === "mouse" && !o.disabled) setActive(i); }}
                onClick={() => choose(i)}>
                <CircleDot size={14} aria-hidden />
                <span>{o.label}</span>
                {o.selected && <Check size={16} aria-hidden />}
              </div>
            ))}
          </div>
        </div>
      </div>, document.body,
    )}
  </>;
});
