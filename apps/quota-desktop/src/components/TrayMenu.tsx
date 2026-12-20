import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ArrowUpRight, Check, ChevronLeft, ChevronRight, CircleGauge, CircleDot, Power, RefreshCw, Sparkles } from "lucide-react";
import "./TrayMenu.css";

export interface MenuData {
  lines: string[];
  details: string;
  update: string | null;
  refresh: string;
  source: string;
  show: string;
  quit: string;
  sources: { id: string; label: string; selected: boolean; effective: boolean }[];
}

interface Snapshot {
  ticket: number;
  dark: boolean;
  data: MenuData;
}

export function MenuContents({ data, choose }: { data: MenuData; choose: (id: string) => void }) {
  const [page, setPage] = useState<"main" | "sources" | "details">("main");
  const sources = page === "sources";
  const current = data.sources.find(s => s.effective);
  const ready = data.sources.length > 0;
  return <div className="qt-tray-sheet" onMouseDown={event => event.preventDefault()}
    onContextMenu={event => event.preventDefault()}>
    {page !== "main" ? <div key="choices" className="qt-tray-choices">
      <button type="button" className="qt-tray-back" onClick={() => setPage("main")}>
        <ChevronLeft size={16} />{sources ? data.source : data.details}
      </button>
      {sources ? <div role="menu" aria-label={data.source} className="qt-tray-options">
        {data.sources.map(option => <button key={option.id} type="button" role="menuitemradio"
          aria-checked={option.selected} onClick={() => choose(option.id)}>
          <span>{option.label}</span>
          {option.selected ? <Check size={16} /> : option.effective && <CircleDot size={14} />}
        </button>)}
      </div> : <div className="qt-tray-options qt-tray-readings">
        {data.lines.map((line, i) => <p key={i}>{line}</p>)}
      </div>}
    </div> : <div key="actions" className="qt-tray-actions">
      <header>
        {data.lines.length > 1 ?
          <button type="button" className="qt-tray-summary" aria-label={data.details}
            onClick={() => setPage("details")}>
            <span>{data.lines[0]}</span><ChevronRight size={15} />
          </button> : <p className="qt-tray-summary">{data.lines[0]}</p>}
        {data.update && <p className="qt-tray-update"><Sparkles size={14} />{data.update}</p>}
      </header>
      <div role="menu" aria-label="QuotaTray">
        {ready && <>
          <button type="button" role="menuitem" onClick={() => choose("refresh")}>
            <RefreshCw size={16} />{data.refresh}
          </button>
          <button type="button" role="menuitem" aria-haspopup="menu" onClick={() => setPage("sources")}>
            <CircleGauge size={16} /><span>{data.source}</span>
            <small>{current?.label}</small><ChevronRight size={15} />
          </button>
        </>}
        <button type="button" role="menuitem" onClick={() => choose("show")}>
          <ArrowUpRight size={16} />{data.show}
        </button>
        <div role="separator" />
        <button type="button" role="menuitem" className="qt-tray-quit" onClick={() => choose("quit")}>
          <Power size={16} />{data.quit}
        </button>
      </div>
    </div>}
  </div>;
}

export default function TrayMenu() {
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const root = useRef<HTMLDivElement>(null);
  useEffect(() => {
    let revision = 0;
    const reload = () => {
      const request = ++revision;
      void invoke<Snapshot | null>("tray_menu_snapshot").then(value => {
        if (request !== revision) return;
        if (value) document.documentElement.classList.toggle("dark", value.dark);
        setSnapshot(value);
      });
    };
    window.addEventListener("qt-menu-open", reload);
    reload();
    return () => {
      ++revision;
      window.removeEventListener("qt-menu-open", reload);
    };
  }, []);
  // 隐藏的 WebView 不保证派发动画帧。布局完成即回报自然高度，由宿主决定是否仍要显示。
  useLayoutEffect(() => {
    if (!snapshot || !root.current) return;
    const height = Math.ceil(root.current.getBoundingClientRect().height);
    void invoke("tray_menu_action", {ticket: snapshot.ticket, action: {type: "ready", height}});
  }, [snapshot]);
  if (!snapshot) return null;
  const send = (id: string) => {
    void invoke("tray_menu_action", {ticket: snapshot.ticket, action: {type: "choose", id}});
  };
  return <div ref={root} className="qt-tray-root">
    <MenuContents key={snapshot.ticket} data={snapshot.data} choose={send} />
  </div>;
}
