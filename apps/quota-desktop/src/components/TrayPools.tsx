import { useId, type ReactNode } from "react";
import { useLang } from "../i18n";
import { groupUsageByPool } from "./providerCardView";
import type { ValidWindowItem } from "./hoverPanelView";

interface TrayPoolsProps {
  windows: ValidWindowItem[];
  selectedWindow: ValidWindowItem | null;
  available: (item: ValidWindowItem) => boolean;
  busy: boolean;
  onSelectWindow: (id: string) => void;
  children: (windows: ValidWindowItem[], labels?: Map<string,string>) => ReactNode;
}

/** 只消费当前快照的窗口 ID。池内短名仅用于显示，不能替代身份。 */
export function TrayPools({ windows, selectedWindow, available, busy, onSelectWindow, children }: TrayPoolsProps) {
  const { t, lang } = useLang();
  const id = useId();
  const pools = groupUsageByPool(windows.map(w => w.item), lang, true);
  if (pools.length < 2) return children(windows);
  const selected = pools.find(group => group.items.some(it => windows[it.index] === selectedWindow));
  const current = selected ?? pools[0];
  const cycle = selected?.items.find(it => windows[it.index] === selectedWindow)?.windowLabel;
  const targets = pools.map(({ items }) => {
    const ready = items.filter(it => windows[it.index].windowId && available(windows[it.index]));
    const target = ready.find(it => cycle && it.windowLabel === cycle) ?? ready[0];
    return target && windows[target.index].windowId;
  });
  const choose = (index: number) => {
    const key = targets[index];
    if (!busy && key && pools[index] !== selected) onSelectWindow(key);
  };
  const labels = new Map(current.items.map(it => [windows[it.index].renderKey,it.windowLabel ?? ""]));
  return <>
    <div className="qt-quota-tabs qt-hover-pools" role="tablist" aria-label={t("card.poolTabs")}>
      {pools.map((pool,i) => (
        <button key={pool.poolId} type="button" role="tab" id={id+i} aria-controls={id}
          aria-selected={current === pool} tabIndex={current === pool ? 0 : -1}
          aria-disabled={busy || !targets[i]} onClick={() => choose(i)}
          onKeyDown={event => {
            if (busy) return;
            const direction = event.key === "ArrowRight" ? 1 : event.key === "ArrowLeft" ? -1 : 0;
            if (!direction && event.key !== "Home" && event.key !== "End") return;
            event.preventDefault();
            let next = event.key === "Home" ? 0 : event.key === "End" ? pools.length-1 : (i+direction+pools.length)%pools.length;
            for (let k=0; k<pools.length && !targets[next]; k++)
              next=(next+(direction || (event.key==="Home"?1:-1))+pools.length)%pools.length;
            if (!targets[next]) return;
            document.getElementById(id+next)?.focus();
            choose(next);
          }}>{pool.poolName}</button>
      ))}
    </div>
    <div role="tabpanel" id={id} aria-labelledby={id+pools.indexOf(current)}>
      {children(current.items.map(it=>windows[it.index]),labels)}
    </div>
  </>;
}
