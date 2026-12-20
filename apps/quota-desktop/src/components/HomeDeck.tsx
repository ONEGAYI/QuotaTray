import { ArrowLeft, ChartSpline, RefreshCw, TriangleAlert } from "lucide-react";
import { type ReactNode, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { ProviderEntry } from "../types";
import { useLang } from "../i18n";
import { Button } from "./ui";
import { ProviderAvatar } from "./ProviderAvatar";
import { HomeContext, type HomeCardStatus } from "./homeContext";
import "../home.css";

export function HomeDeck({ entries, onUsage, children, visible = true }: {
  visible?: boolean;
  entries: ProviderEntry[];
  onUsage: (id: string, trend?: HomeCardStatus["trend"]) => void;
  children: ReactNode;
}) {
  const { t, lang } = useLang();
  const zh = lang === "zh";
  const [target, setTarget] = useState<string | null>(null);
  const [only, setOnly] = useState(false);
  const [batch, setBatch] = useState(false);
  const [cards, setCards] = useState(new Map<string, HomeCardStatus>());
  const [refreshers] = useState(() => new Map<string, () => Promise<unknown>>());
  const root = useRef<HTMLDivElement>(null);
  const scroll = useRef(0);
  const previous = useRef<string | null>(null);
  const focus = entries.some(e => e.id === target) ? target : null;
  const report = useCallback((id: string, status: HomeCardStatus | null) => {
    setCards(old => {
      const next = new Map(old);
      if (status) next.set(id, status);
      else next.delete(id);
      return next;
    });
  }, []);
  const open = useCallback((id: string) => {
    if (!previous.current) scroll.current = root.current?.closest(".qt-main-content")?.scrollTop ?? 0;
    setTarget(id);
  }, []);
  const value = useMemo(() => ({ focus, onlyAttention: only, open, report, refreshers }),
    [focus, only, open, report, refreshers]);

  useLayoutEffect(() => {
    const last = previous.current;
    if (last === focus) return;
    previous.current = focus;
    const scroller = root.current?.closest(".qt-main-content");
    if (scroller) {
      // Android 同步开启后，本机列表上方还有电脑快照；聚焦滚到本机栏，不跳回快照顶端。
      const offset = root.current!.getBoundingClientRect().top - scroller.getBoundingClientRect().top;
      scroller.scrollTop = focus ? (document.body.classList.contains("qt-mobile-runtime")
        ? Math.max(0, scroller.scrollTop + offset) : 0) : scroll.current;
    }
    const from = Array.from(root.current?.querySelectorAll<HTMLElement>("[data-card-id]") ?? [])
      .find(card => card.dataset.cardId === last);
    if (focus) root.current?.querySelector(".qt-home-rail [aria-pressed=true]")?.scrollIntoView?.({ inline: "nearest", block: "nearest" });
    const button = focus ? root.current?.querySelector<HTMLElement>(".qt-home-back") :
      from?.querySelector<HTMLElement>("[data-home-current]") ?? root.current?.querySelector<HTMLElement>(".qt-home-filter");
    button?.focus({ preventScroll: true });
    if (!focus) {
      setTarget(null);
      from?.scrollIntoView?.({ block: "nearest" });
    }
  }, [focus]);

  useEffect(() => {
    if (!focus) return;
    const back = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !e.defaultPrevented && root.current?.getClientRects().length
        && !document.querySelector('[role="dialog"]')) setTarget(null);
    };
    document.addEventListener("keydown", back);
    return () => document.removeEventListener("keydown", back);
  }, [focus]);

  // 一次聚焦会话只占一层；切换账户和开关子弹窗不另压聚焦记录。
  const focusedPage = !!focus && visible;
  useEffect(() => {
    if (!focusedPage || !document.body.classList.contains("qt-mobile-runtime")) return;
    const token = crypto.randomUUID();
    window.history.pushState({ ...window.history.state, qtHomeFocus: token }, "");
    const pop = (event: PopStateEvent) => {
      if (event.state?.qtHomeFocus !== token) setTarget(null);
    };
    window.addEventListener("popstate", pop);
    return () => {
      window.removeEventListener("popstate", pop);
      const state = window.history.state;
      if (state?.qtHomeFocus === token && !state.qtDialogId && !state.qtSelect) window.history.back();
    };
  }, [focusedPage]);

  const count = entries.filter(e => cards.get(e.id)?.attention).length;
  const ready = entries.filter(e => e.enabled && !cards.get(e.id)?.busy);
  const refresh = async () => {
    if (batch) return;
    setBatch(true);
    try {
      // 单卡沿用原本的桌面命令/手机缓存失效路径，失败反馈在对应账户显示。
      await Promise.allSettled(ready.map(e => refreshers.get(e.id)?.()));
    } finally {
      setBatch(false);
    }
  };
  return <HomeContext.Provider value={value}>
    <div ref={root} className={focus ? "qt-home is-focused" : "qt-home"}>
      {!!entries.length && <div className="qt-home-tools">
        {focus ? <>
          <Button className="qt-home-back" variant="ghost" icon={ArrowLeft} onClick={() => setTarget(null)}>
            {zh ? "返回总览" : "Back to overview"}
          </Button>
          <Button icon={ChartSpline} onClick={() => onUsage(focus, cards.get(focus)?.trend)}>{zh ? "查看走势" : "View trend"}</Button>
        </> : <>
          <h2>{zh ? "账户总览" : "Overview"} <small>{t("app.accountCount", { count: entries.length })}</small></h2>
          <Button className="qt-home-filter" icon={TriangleAlert} aria-pressed={only} onClick={() => setOnly(!only)}>
            {zh ? "需关注" : "Attention"} {count}
          </Button>
          <Button className="qt-home-renew" aria-busy={batch} disabled={batch || !ready.length}
            aria-label={zh ? "刷新全部账户" : "Refresh all accounts"} icon={RefreshCw} onClick={refresh}>
            <span>{zh ? "刷新全部" : "Refresh all"}</span>
          </Button>
        </>}
      </div>}
      {only && !focus && count === 0 && <div className="qt-empty-state">
        <p>{zh ? "当前没有需关注的账户" : "No accounts need attention"}</p>
        <Button variant="ghost" onClick={() => setOnly(false)}>{zh ? "显示全部" : "Show all"}</Button>
      </div>}
      {focus && <nav className="qt-home-rail" aria-label={t("app.accounts")}>
        {entries.map(e => <button key={e.id} type="button" aria-pressed={focus === e.id} onClick={() => open(e.id)}>
          <ProviderAvatar avatar={e.avatar} entryName={e.name} nativeId={e.kind.type === "native" ? e.kind.provider : null}
            className="qt-home-mini" />
          <span>{e.name}<small>{cards.get(e.id)?.attention && <TriangleAlert size={13} />}{cards.get(e.id)?.quick}</small></span>
        </button>)}
      </nav>}
      {children}
    </div>
  </HomeContext.Provider>;
}
