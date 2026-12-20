import { ArrowLeftRight, Check, SlidersHorizontal } from "lucide-react";
import { useEffect, useState } from "react";
import type { HomeCardStatus } from "./homeContext";
import type { UsagePoolItem } from "./providerCardView";
import { chosenHomeWindows, homeWindows, primaryValue } from "./providerCardView";
import type { ProviderEntry } from "../types";
import { useLang } from "../i18n";
import { remainingPercent, resetCountdown, windowShortLabel } from "../display";
import { Button, DialogShell, IconButton } from "./ui";
import { MobileQuotaWindow, quotaTime } from "./MobileQuotaWindow";
import { HomeMeter } from "./HomeMeter";

function readPins(key: string): string[] {
  try {
    const pins = JSON.parse(localStorage.getItem(key) ?? "[]");
    return Array.isArray(pins) && pins.length === 2 && pins[0] !== pins[1]
      && pins.every(pin => typeof pin === "string") ? pins : [];
  } catch {
    return [];
  }
}

interface Props {
  entry: ProviderEntry;
  ids?: string[];
  items: UsagePoolItem[];
  pool: string;
  mobileWindows: boolean;
  low: boolean[];
  singleLabel?: string;
  focused: boolean;
  onFocus: () => void;
  historyKeys: (string | null)[];
  onQuick: (value: Pick<HomeCardStatus, "quick" | "trend">) => void;
  onFeedback: (message: string) => void;
}

export function HomeWindows({ entry, ids, historyKeys, items, pool, mobileWindows, low, singleLabel, focused, onFocus, onQuick, onFeedback }: Props) {
  const { t, lang } = useLang();
  const zh = lang === "zh";
  const storeKey = "qt.home.windows.v1:" + JSON.stringify([entry.id, pool]);
  // 按账户与模型池挂载，切池后读取该池独立的左右顺序。
  const [pins, setPins] = useState(() => readPins(storeKey));
  const [selected, setSelected] = useState("");
  const [draft, setDraft] = useState<string[] | null>(null);
  const [side, setSide] = useState(0);
  const windows = homeWindows(items, ids).map(item => {
    const { index, data, windowLabel } = item;
    const label = items.length > 1 ? windowLabel ?? windowShortLabel(data.plan_name, index, lang) : singleLabel;
    const value = primaryValue(data, lang, label, entry.primary_metric);
    const percent = remainingPercent(data);
    const ratio = percent ?? (data.remaining != null && data.total != null && data.total > 0
      ? data.remaining * 100 / data.total : null);
    return { ...item, ...value, ratio, reset: resetCountdown(data.reset_at) };
  });
  const pinned = chosenHomeWindows(windows, pins);
  const visible = focused ? [...pinned, ...windows.filter(w => !pinned.includes(w))] : pinned;
  const active = visible.find(w => w.key === selected) ?? pinned[0];
  const preview = focused ? active : pinned[0];
  const quick = preview ? [preview.unit, preview.value].filter(Boolean).join(" ") : "—";
  const windowKey = preview && historyKeys[preview.index];
  const metric = preview?.value.endsWith("%") ? "percent" : "absolute";
  useEffect(() => {
    onQuick({ quick, trend: windowKey === undefined ? undefined : { windowKey, metric } });
  }, [onQuick, quick, windowKey, metric]);
  const choice = chosenHomeWindows(windows, draft ?? pins);
  const left = zh ? "左侧" : "Left";
  const right = zh ? "右侧" : "Right";
  const picker = zh ? "首页显示窗口" : "Overview windows";
  const save = () => {
    const next = choice.map(w => w.key);
    try {
      localStorage.setItem(storeKey, JSON.stringify(next));
    } catch {
      onFeedback(zh ? "无法保存，窗口选择仅本次生效" : "Could not save. Selection applies to this session only.");
    }
    setPins(next);
    setDraft(null);
  };
  const replace = (key: string) => {
    const next = choice.map(w => w.key);
    if (next[1 - side] === key) next.reverse();
    else {
      next[side] = key;
      setSide(1 - side);
    }
    setDraft(next);
  };

  if (!active) return <div className="qt-provider-balance "><span>{t("card.noData")}</span><strong>—</strong></div>;
  return <div className="qt-home-windows">
    {focused && <div className="qt-home-lens" data-amount={active.ratio == null}>
      <div key={active.key}>
        <span>{active.label}</span>
        <strong className={low[active.index] ? "is-alert" : ""}>{active.value}</strong>
        {active.unit && <span>{active.unit}</span>}
      </div>
    </div>}
    <div className={`qt-provider-balance ${items.length > 1 ? "is-multi" : ""}`}>
      {visible.map(w => {
        const { data, index, label, value, unit, reset, ratio, key } = w;
        const current = active === w;
        const meter = (percent: number) => <HomeMeter ring={focused && current} percent={percent}
          alert={low[index]} label={label + " · " + t("dav.remaining")} />;
        const activate = () => { setSelected(key); if (!focused) onFocus(); };
        return <div className="qt-home-window" key={key} data-selected={focused && current}
          role="button" tabIndex={0} aria-label={[entry.name, label, unit, value].filter(Boolean).join(" · ")}
          aria-pressed={focused ? current : undefined} data-home-current={current ? "" : undefined}
          onClick={activate}
          onKeyDown={event => {
            if (event.key === "Enter" || event.key === " ") {
              event.preventDefault();
              activate();
            }
          }}>
          {mobileWindows ? <MobileQuotaWindow data={data} index={index} single={items.length === 1}
            metric={entry.primary_metric ?? "auto"} alert={low[index]} renderMeter={meter} /> : <>
            <div className="qt-home-value">
              <span>{label}</span>
              <strong className={low[index] ? "is-alert" : ""}>
                {unit && <small>{unit}</small>}{value}
              </strong>
            </div>
            {ratio != null && meter(ratio)}
            {reset && <small className="qt-balance-reset">{t("card.resetIn", { time: reset })}</small>}
          </>}
        </div>;
      })}
    </div>
    {windows.length >= 2 && <IconButton className="qt-home-pick" icon={SlidersHorizontal} label={picker}
      onClick={() => { setDraft(pinned.map(w => w.key)); setSide(0); }} />}
    {draft && choice.length === 2 && <DialogShell className="qt-home-picker" title={picker} description={entry.name}
      closeLabel={t("common.cancel")} onClose={() => setDraft(null)}
      footer={<>
        <Button variant="ghost" onClick={() => { setDraft([]); setSide(0); }}>{zh ? "恢复默认" : "Reset"}</Button>
        <Button variant="primary" icon={Check} onClick={save}>{zh ? "应用到首页" : "Apply"}</Button>
      </>}>
      <div className="qt-home-sides">
        <button type="button" aria-pressed={side === 0} onClick={() => setSide(0)}>{left}<b>{choice[0].label}</b></button>
        <IconButton icon={ArrowLeftRight} label={zh ? "交换左右顺序" : "Swap sides"}
          onClick={() => setDraft([choice[1].key, choice[0].key])} />
        <button type="button" aria-pressed={side === 1} onClick={() => setSide(1)}>{right}<b>{choice[1].label}</b></button>
      </div>
      {windows.map(w => <button key={w.key} type="button" className="qt-home-option" aria-pressed={choice.includes(w)}
        onClick={() => replace(w.key)}>
        <span>{w.label}{w.data.reset_at != null && w.data.reset_at > 0 && w.data.reset_at <= 8.64e15 && <small>
          {t("dav.reset", { time: quotaTime(w.data.reset_at, lang) })}
        </small>}</span>
        <b className={low[w.index] ? "is-alert" : ""}>{w.unit} {w.value}</b>
        <small>{choice[0] === w ? left : choice[1] === w ? right : ""}</small>
      </button>)}
      {windows.some(w => !choice.includes(w) && low[w.index]) &&
        <p>{zh ? "未展示的低额度窗口仍会提示" : "Low windows still trigger alerts when hidden."}</p>}
    </DialogShell>}
  </div>;
}
