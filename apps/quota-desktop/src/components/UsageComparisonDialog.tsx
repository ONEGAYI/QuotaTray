import { PrismSelect } from "./PrismSelect";
import { Plus } from "lucide-react";
import { useState } from "react";
import { useLang } from "../i18n";
import { ProviderAvatar } from "./ProviderAvatar";
import { markerNetText } from "../display";
import type { ProviderEntry, UsageComparisonSeries } from "../types";
import {
  MAX_USAGE_COMPARISONS,
  addUsageComparison,
  usageComparisonConflict,
  usageComparisonId,
} from "./usageComparisonView";
import { Button, DialogShell } from "./ui";

export interface UsageComparisonCandidate {
  id: string;
  providerId: string;
  providerName: string;
  windowKey: string;
  windowName: string;
  metric: "absolute" | "percent";
  unit: string;
  latest?: number;
  provider: ProviderEntry;
  quantity: "used" | "remaining";
}

export function UsageComparisonDialog({
  candidates,
  selected,
  onManage,
  onClose,
  onSave,
}: {
  candidates: UsageComparisonCandidate[];
  selected: UsageComparisonSeries[];
  onManage: () => void;
  onClose: () => void;
  onSave: (next: UsageComparisonSeries[]) => Promise<void>;
}) {
  const { lang, t } = useLang();
  const zh = lang === "zh";
  const [draft, setDraft] = useState("");
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const selectedIds = new Set(selected.map((item) => usageComparisonId(item.provider_id, item.window_key, item.metric)));
  const selectedUnits = candidates.filter((item) => selectedIds.has(item.id)).map((item) => item.unit);
  const conflict = (item: UsageComparisonCandidate) => usageComparisonConflict(selectedUnits, item.unit);
  const defaultChoice = (items: UsageComparisonCandidate[]) =>
    items.find((item) => !selectedIds.has(item.id) && !conflict(item)) ?? items[0];
  // 只记录用户选择的身份；历史刷新时始终从本轮候选取名称与读数。
  const candidate = candidates.find((item) => item.id === draft) ?? defaultChoice(candidates);
  const accounts = Array.from(new Map(candidates.map((item) => [item.providerId, item.providerName])));
  const windows = candidates.filter((item) => item.providerId === candidate?.providerId);
  const windowNames = Array.from(new Map(windows.map((item) => [item.windowKey, item.windowName])));
  const metrics = windows.filter((item) => item.windowKey === candidate?.windowKey);
  const atLimit = selected.length >= MAX_USAGE_COMPARISONS;
  const preview = candidate && addUsageComparison(selected, candidate);
  const slot = preview?.ok ? preview.value[selected.length].color_slot : null;
  const unitConflict = candidate && conflict(candidate);
  const duplicate = candidate && selectedIds.has(candidate.id);
  const choose = (items: UsageComparisonCandidate[]) => {
    setDraft(defaultChoice(items)?.id ?? "");
    setError("");
  };
  const submit = async () => {
    if (!preview?.ok || unitConflict || pending) return;
    setPending(true);
    setError("");
    try {
      await onSave(preview.value);
      onClose();
    } catch (err) {
      setError(t("usage.saveFailed", { msg: String(err) }));
    } finally {
      setPending(false);
    }
  };

  return (
    <DialogShell
      title={t("usage.addCombination")}
      onClose={onClose}
      closeLabel={t("common.close")}
      size="sm"
      className="qt-dialog-usage-comparison"
      backdropClassName="qt-usage-dialog-backdrop"
      closeOnBackdrop
      footer={<>
        <span className="qt-usage-dialog-count">{t("usage.combinationCount", { count: selected.length })} {zh ? "已添加" : "added"}</span>
        <Button variant="ghost" onClick={onClose}>{t("common.cancel")}</Button>
        {atLimit
          ? <Button variant="primary" onClick={onManage}>{zh ? "管理组合" : "Manage series"}</Button>
          : <Button variant="primary" icon={Plus} disabled={pending || !preview?.ok || !!unitConflict} onClick={submit}>
              {zh ? "加入对比" : "Add to chart"}
            </Button>}
      </>}
    >
      {error && <div className="qt-inline-error" role="alert">{error}</div>}
      <div className="qt-usage-add-form">
        {atLimit ? (
          <div className="qt-inline-warning">{zh ? "最多对比 4 个组合，请先移除一个。" : "Remove a series first. The limit is four."}</div>
        ) : !candidate ? (
          <div className="qt-inline-warning">{t("usage.noCandidate")}</div>
        ) : (
          <>
            <label className="qt-field">
              <span>{zh ? "账户" : "Account"}</span>
              <PrismSelect className="qt-select" disabled={pending} value={candidate.providerId}
                onChange={(event) => choose(candidates.filter((item) => item.providerId === event.target.value))}>
                {accounts.map(([id, name], index) => <option key={id} value={id}>
                  {name}{accounts.some(([otherId, label]) => otherId !== id && label === name) ? ` · #${index + 1}` : ""}
                </option>)}
              </PrismSelect>
            </label>
            <label className="qt-field">
              <span>{t("usage.modelOrWindow")}</span>
              <PrismSelect className="qt-select" disabled={pending} value={candidate.windowKey}
                onChange={(event) => choose(windows.filter((item) => item.windowKey === event.target.value))}>
                {windowNames.map(([key, name]) => <option key={key} value={key}>{name}</option>)}
              </PrismSelect>
            </label>
            <label className="qt-field">
              <span>{zh ? "度量" : "Metric"}</span>
              <PrismSelect className="qt-select" disabled={pending} value={candidate.metric}
                onChange={(event) => choose(metrics.filter((item) => item.metric === event.target.value))}>
                {metrics.map((item) => <option key={item.id} value={item.metric}>
                  {item.metric === "percent" ? t("usage.remainingPercent") :
                    `${item.quantity === "used" ? (zh ? "已用" : "Used") : (zh ? "剩余" : "Remaining")} ${item.unit}`}
                </option>)}
              </PrismSelect>
            </label>
            <div className="qt-usage-add-preview">
              <ProviderAvatar avatar={candidate.provider.avatar} nativeId={candidate.provider.kind.type === "native" ? candidate.provider.kind.provider : null} entryName={candidate.providerName} />
              <span>
                <strong>{candidate.providerName}</strong>
                <small><i data-slot={slot} style={{ background: slot == null ? "var(--qt-text-soft)" : `var(--qt-series-${slot + 1})` }} />{candidate.windowName}</small>
              </span>
              <b>{candidate.latest == null ? "—" : markerNetText(candidate.latest, candidate.metric, candidate.unit)}</b>
            </div>
            {duplicate && <div className="qt-inline-warning" role="alert">
              {zh ? "这个组合已在图中，请换一个窗口或度量。" : "Already added. Choose another window or metric."}
            </div>}
            {unitConflict && <div className="qt-inline-warning" role="alert">{t("usage.unitConflict", { unit: unitConflict })}</div>}
          </>
        )}
      </div>
    </DialogShell>
  );
}
