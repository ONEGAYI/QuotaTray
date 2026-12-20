import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useId, useRef, useState } from "react";
import { api, type WebDavView } from "../api";
import { useNativeMetas } from "../queries";
import { useLang, type TextKey } from "../i18n";
import { CodeXml, FileCode, RefreshCw } from "lucide-react";
import { providerIconUrl } from "./providerIcon";
import { MobileQuotaWindow, quotaTime } from "./MobileQuotaWindow";
import { Badge, Button } from "./ui";

const platforms: Record<string, string> = {
  claude: "Claude", codex: "Codex", gemini: "Gemini", grok: "Grok", antigravity: "Antigravity",
};
type SnapshotRows = WebDavView["rows"];

// 本机配置名按原文显示；只有无名称的旧快照才需要按同类顺序编号。
export function useSnapshotLabels(rows: SnapshotRows) {
  const { t } = useLang();
  const { data: metas } = useNativeMetas();
  const counts = new Map<string, number>();
  const index = new Map<string, number>();
  for (const row of rows) counts.set(row.provider, (counts.get(row.provider) ?? 0) + 1);
  return rows.map(({ provider, name }) => {
    const source = provider === "template" ? t("edit.tabTemplate")
      : provider === "script" ? t("edit.tabScript")
      : platforms[provider] ?? metas?.find(m => m.id === provider)?.name ?? provider;
    const n = (index.get(provider) ?? 0) + 1;
    index.set(provider, n);
    const fallback = counts.get(provider) === 1 ? source : `${source} #${n}`;
    return { title: name?.trim() ? name : fallback, source: name?.trim() && name !== source ? source : null };
  });
}

export function SnapshotLogo({ provider }: { provider: string }) {
  const logo = providerIconUrl(provider);
  const Icon = provider === "script" ? CodeXml : FileCode;
  return <span className="qt-dav-logo" data-source={provider}>
    {logo ? <img src={logo} alt="" /> : <Icon size={18} aria-hidden="true" />}
  </span>;
}

const errors = ["address", "credentials", "network", "invalid", "older", "local", "missing", "changed", "noSamples"];
const steps = ["base", "folder", "read", "create", "upload"];
const validStatus = (n: unknown): n is number =>
  typeof n === "number" && Number.isInteger(n) && n >= 100 && n <= 599;

// 只显示受控的步骤、数字状态和本地文案；不回显 IPC 原文、URL、跳转目标或响应体。
export function davError(reason: unknown, t: ReturnType<typeof useLang>["t"]): string {
  if (typeof reason === "string" && errors.includes(reason)) return t(`dav.${reason}` as TextKey);
  if (!reason || typeof reason !== "object") return t("dav.network");
  const meta = "http" in reason ? reason.http : "connection" in reason ? reason.connection : null;
  if (!meta || typeof meta !== "object" || !("step" in meta) ||
      typeof meta.step !== "string" || !steps.includes(meta.step)) return t("dav.network");
  const step = t(`dav.${meta.step}` as TextKey);
  if (!("status" in meta) || !validStatus(meta.status)) return step + " · " + t("dav.network");
  const property = "property" in meta && validStatus(meta.property) ? meta.property : undefined;
  const code = property ?? meta.status;
  const detail = property ? ` · ${t("dav.property")} HTTP ${property}` : "";
  let key: TextKey = "dav.unexpected";
  if ([301, 302, 303, 307, 308].includes(meta.status)) key = "dav.redirect";
  else if (code === 401 || code === 403) key = "dav.auth";
  else if (code === 429 || code === 507) key = "dav.limited";
  else if (code === 404 && (meta.step === "folder" || meta.step === "read")) key = "dav.missing";
  else if (code === 409 || code === 412) key = "dav.conflict";
  else if (meta.step === "base" || meta.step === "folder") key = "dav.directory";
  return `${step} · HTTP ${meta.status}${detail} · ${t(key)}`;
}

export function useWebDav(enabled = true) {
  return useQuery({
    queryKey: ["webdav"], queryFn: () => api.webdavStatus(), enabled,
    networkMode: "always", refetchOnWindowFocus: false, retry: false,
  });
}

function SnapshotWindows({ provider, windows }: Pick<SnapshotRows[number], "provider" | "windows">) {
  const { t } = useLang();
  const [selected, setSelected] = useState<string>();
  const id = useId();
  // 仅 AGY 的「池 · 周期」是分组键。Claude 的 week·Opus 等仍是独立窗口。
  const pools = new Map<string, typeof windows>();
  for (const value of windows) {
    const split = provider === "antigravity" ? value.label.indexOf(" · ") : -1;
    const pool = split < 0 ? "" : value.label.slice(0, split);
    const group = pools.get(pool) ?? [];
    group.push(split < 0 ? value : { ...value, label: value.label.slice(split + 3) });
    pools.set(pool, group);
  }
  const keys = Array.from(pools.keys());
  const active = selected != null && pools.has(selected) ? selected : keys[0];
  const items = pools.get(active) ?? [];
  const multiple = keys.length > 1;
  const label = (pool: string) => /^#\d+$/.test(pool) ? t("dav.pool", { count: pool.slice(1) }) : pool;
  const tabId = (index: number) => `${id}-tab-${index}`;

  return <div className="qt-quota-pool">
    {multiple ? (
      <div className="qt-quota-tabs" role="tablist" aria-label={t("card.poolTabs")}>
        {keys.map((pool, i) => (
          <button type="button" role="tab" id={tabId(i)} key={pool}
            aria-controls={id} aria-selected={active === pool} tabIndex={active === pool ? 0 : -1}
            onClick={event => {
              setSelected(pool);
              event.currentTarget.scrollIntoView?.({ block: "nearest", inline: "nearest" });
            }}
            onKeyDown={event => {
              const next = event.key === "ArrowRight" ? (i + 1) % keys.length
                : event.key === "ArrowLeft" ? (i + keys.length - 1) % keys.length
                : event.key === "Home" ? 0 : event.key === "End" ? keys.length - 1 : null;
              if (next == null) return;
              event.preventDefault();
              setSelected(keys[next]);
              document.getElementById(tabId(next))?.focus();
            }}>
            {label(pool) || t("dav.otherPool")}
          </button>
        ))}
      </div>
    ) : active && <h4>{label(active)}</h4>}
    <div id={id} role={multiple ? "tabpanel" : undefined} tabIndex={multiple ? 0 : undefined}
      aria-labelledby={multiple ? tabId(keys.indexOf(active)) : undefined}>
      {items.map(({ label, remaining, unit, used, total, valid, reset_at }, index) =>
        <MobileQuotaWindow key={index} index={index} single={items.length === 1} metric="amount"
          data={{ plan_name: label, remaining: remaining ?? undefined, unit: unit ?? "%", used, total,
            is_valid: valid, reset_at: reset_at ?? undefined }} />)}
    </div>
  </div>;
}

export function DesktopQuotas({ localCount = 0 }: { localCount?: number }) {
  const { t, lang } = useLang();
  const qc = useQueryClient();
  const { data } = useWebDav();
  const enabled = data?.enabled;
  const labels = useSnapshotLabels(data?.rows ?? []);
  const pull = useRef<{ x: number; y: number; id: number } | null>(null);
  const running = useRef(false);
  const [busy, setBusy] = useState(false);
  const refresh = useCallback(async () => {
    if (running.current) return;
    running.current = true;
    setBusy(true);
    try {
      const before = qc.getQueryData<WebDavView>(["webdav"]);
      let failed = false;
      try {
        await api.webdavSync();
      } catch {
        failed = true;
      }
      // 账户页与管理页共用一份状态。后端优先提供具体失败步骤；仅 IPC
      // 未返回状态且没有新结果时补通用提示，不让旧警告盖住另一个入口的成功。
      await qc.invalidateQueries({ queryKey: ["webdav"] });
      if (failed) {
        qc.setQueryData<WebDavView>(["webdav"], current =>
          current?.enabled && !current.error && current.rows === before?.rows
            ? { ...current, error: "network" } : current);
      }
    } finally {
      setBusy(false);
      running.current = false;
    }
  }, [qc]);
  useEffect(() => {
    if (!enabled) return;
    const resume = () => { if (!document.hidden) void refresh(); };
    resume();
    document.addEventListener("visibilitychange", resume);
    return () => document.removeEventListener("visibilitychange", resume);
  }, [enabled, refresh]);
  if (!enabled) return null;
  return <>
    <section className="qt-dav-stack qt-dav-remote" aria-label={t("dav.remote")}
      onTouchStart={({ currentTarget, touches }) => {
        const start = touches[0];
        const top = currentTarget.closest(".qt-main-content")?.scrollTop ?? 0;
        pull.current = !running.current && top <= 0 && touches.length === 1
          ? {x: start.clientX, y: start.clientY, id: start.identifier} : null;
      }}
      onTouchMove={({ currentTarget, touches }) => {
        const start = pull.current;
        if (!start) return;
        const dy = touches[0].clientY - start.y;
        if (touches.length !== 1 || dy < -4 || Math.abs(touches[0].clientX-start.x) > Math.max(12, dy)) {
          pull.current = null;
          delete currentTarget.dataset.pull;
          return;
        }
        currentTarget.dataset.pull = dy >= 64 ? "ready" : "drag";
      }}
      onTouchCancel={({currentTarget}) => {
        pull.current = null;
        delete currentTarget.dataset.pull;
      }}
      onTouchEnd={({currentTarget, changedTouches}) => {
        const start = pull.current;
        pull.current = null;
        delete currentTarget.dataset.pull;
        const end = changedTouches[0];
        if (start && end?.identifier === start.id && end.clientY-start.y >= 64 &&
            (currentTarget.closest(".qt-main-content")?.scrollTop ?? 0) <= 0) void refresh();
      }}>
      <div className="qt-dav-line">
        <h2 className="qt-dav-group">{t("dav.remote")} <Badge>{data.rows.length}</Badge> <small>{t("dav.readOnly")}</small></h2>
        <Button variant="ghost" className="qt-dav-refresh" icon={RefreshCw} disabled={busy}
          aria-busy={busy} aria-label={t("dav.pull")} onClick={refresh}>{t(busy ? "dav.working" : "dav.refresh")}</Button>
      </div>
      {data.error && <p role="status" className="qt-inline-warning">{davError(data.error, t)} {data.rows.length > 0 && t("dav.cached")}</p>}
      {data.rows.map(({ provider, slot, at, windows }, i) =>
        <article key={slot ?? i} className="qt-dav-card">
          <div className="qt-dav-brand">
            <SnapshotLogo provider={provider} />
            <div className="qt-dav-identity">
              <h3>{labels[i].title}</h3>
              <div className="qt-dav-meta">
                {labels[i].source && <span>{labels[i].source}</span>}
                <time dateTime={new Date(at).toISOString()}>{t("dav.queried", { time: quotaTime(at, lang) })}</time>
              </div>
            </div>
          </div>
          <SnapshotWindows provider={provider} windows={windows} />
        </article>)}
    </section>
    {localCount > 0 && <h2 className="qt-dav-group qt-dav-local">{t("dav.localAccounts")} <Badge>{localCount}</Badge></h2>}
  </>;
}
