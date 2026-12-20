import { Clock3 } from "lucide-react";
import { preferMetric, remainingPercent, windowShortLabel } from "../display";
import { useLang } from "../i18n";
import type { UiLang } from "../i18n/zh";
import type { PrimaryMetric, UsageData } from "../types";

export function quotaTime(value: number, lang: UiLang) {
  const date = new Date(value);
  return date.toLocaleString(lang === "zh" ? "zh-CN" : "en-US", {
    year: date.getFullYear() === new Date().getFullYear() ? undefined : "numeric",
    month: "short", day: "numeric", hour: "2-digit", minute: "2-digit", hourCycle: "h23",
  });
}

interface Props {
  data: UsageData;
  index: number;
  single: boolean;
  metric: PrimaryMetric;
  alert?: boolean;
  renderMeter?: (percent: number) => React.ReactNode;
}

/** 同一行只突出一个主读数。金额、计次优先保留单位，缺分母不画比例条。 */
export function MobileQuotaWindow({ data, index, single, metric, alert, renderMeter }: Props) {
  const { lang, t } = useLang();
  const { remaining, total, used, unit, reset_at: reset, is_valid: valid } = data;
  const label = data.plan_name?.trim() ? windowShortLabel(data.plan_name, index, lang)
    .split(/\s*·\s*/).map(part => {
      if (/^(week(ly)?|周限)$/i.test(part)) return t("dav.week");
      if (/^(month(ly)?|月限)$/i.test(part)) return t("dav.month");
      if (/^daily$/i.test(part)) return t("dav.day");
      if (part === "five_hour") return t("dav.hourQuota", { count: 5 });
      if (/^\d+h$/.test(part)) return t("dav.hourQuota", { count: part.slice(0, -1) });
      return part;
    }).join(" · ") : "";
  const name = label || (!single ? windowShortLabel(undefined, index, lang)
    : remaining == null && total == null && unit !== "%" && used != null ? t("dav.usage")
    : unit && unit !== "%" && total == null && remaining != null ? t("dav.balance")
    : t("dav.allowance"));

  const percent = remainingPercent(data);
  const ratio = percent ?? (unit !== "%" && remaining != null && total != null && total > 0
    ? remaining / total * 100 : null);
  const meter = valid === false || ratio == null ? null : Math.min(100, Math.max(0, ratio));
  const amount = (n: number) => unit ? `${n} ${unit}` : String(n);
  const main = preferMetric(metric,
    () => percent == null ? null : `${Number(percent.toFixed(2))}%`,
    () => remaining == null || unit === "%" ? null : amount(remaining),
  );
  const value = main ?? (used != null ? amount(used) : total != null ? amount(total) : null);
  const caption = main != null ? "dav.remaining" : used != null ? "dav.used" : "dav.total";
  const details: string[] = [];
  if (unit !== "%") {
    if (used != null && main != null) details.push(`${t("dav.used")} ${total == null ? amount(used) : used}`);
    if (total != null && caption !== "dav.total") details.push(`${t("dav.total")} ${amount(total)}`);
  }
  const resetTime = reset != null && reset > 0 && reset <= 8.64e15 ? reset : null;
  return <div className="qt-quota-window" role="group" aria-label={name}>
    <div className="qt-quota-line">
      <span className="qt-quota-label">{name}</span>
      <div className="qt-quota-value">
        {value == null ? (valid !== false && t("dav.unreported")) :
          <>{t(caption)} <strong className={alert ? "is-alert" : undefined}>{value}</strong></>}
        {valid === false && <span className="qt-quota-unavailable">{t("dav.unavailable")}</span>}
      </div>
    </div>
    {meter != null && (renderMeter ? renderMeter(meter) : <div className="qt-quota-track" role="meter" aria-label={`${name} · ${t("dav.remaining")}`}
      aria-valuemin={0} aria-valuemax={100} aria-valuenow={Number(meter.toFixed(2))}>
      <span className={alert ? "is-alert" : undefined} style={{ width: `${meter}%` }} />
    </div>)}
    {(resetTime != null || details.length > 0) && <div className="qt-quota-details">
      {resetTime != null && <time dateTime={new Date(resetTime).toISOString()}>
        <Clock3 size={13} aria-hidden="true" />{t("dav.reset", { time: quotaTime(resetTime, lang) })}
      </time>}
      {details.length > 0 && <span>{details.join(" · ")}</span>}
    </div>}
  </div>;
}
