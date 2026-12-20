import { ArrowLeft, ChevronDown, ChevronRight, ChevronUp } from "lucide-react";
import { useState } from "react";
import type { NativeMeta } from "../types";
import { useLang } from "../i18n";
import { groupNativeProviders } from "./nativeProviderGroups";
import { isLightLogo, providerIconUrl } from "./providerIcon";

export function PlatformIcon({ id }: { id: string }) {
  const url = providerIconUrl(id);
  return <span className={`qt-native-picker-value-icon${isLightLogo(id) ? " is-light-logo" : ""}`} aria-hidden="true">
    {url ? <img src={url} alt="" /> : id.slice(0, 1).toUpperCase()}
  </span>;
}

// 单平台直达，含多个站点/产品的平台再选具体路由。不会用假数据补齐缺项。
export function NativeProviderPicker({ metas, mobile, onChange, onBack }: {
  metas: NativeMeta[];
  mobile: boolean;
  onChange: (meta: NativeMeta) => void;
  onBack?: () => void;
}) {
  const { lang, t } = useLang();
  const zh = lang === "zh";
  const [more, setMore] = useState(false);
  const [family, setFamily] = useState("");
  const groups = groupNativeProviders(metas);
  const selected = groups.find(group => group.key === family);
  const local = groups.filter(group => group.providers[0].uses_cli_credentials);
  const remote = groups.filter(group => !group.providers[0].uses_cli_credentials);
  const labels: Record<string, string> = {
    siliconflow: "SiliconFlow", kimi: "Kimi", zhipu: t("edit.platformGroupZhipu"),
    zai: "Z.ai", minimax: "MiniMax",
  };
  function grid(items: typeof groups) {
    return <div className="qt-catalog-grid">
      {items.map(group => (
        <button key={group.key} type="button" onClick={() => {
          if (group.providers.length === 1) onChange(group.providers[0]);
          else setFamily(group.key);
        }}>
          <PlatformIcon id={group.iconProviderId} />
          <span>{group.providers.length > 1 ? labels[group.key] ?? group.label : group.label}</span>
          <ChevronRight size={15} aria-hidden />
        </button>
      ))}
    </div>;
  }
  const limit = mobile ? 8 : 4;
  return <section className="qt-platform-catalog" aria-label={t("edit.platform")}>
    {(selected || onBack) && <button type="button" className="qt-catalog-link"
      onClick={() => selected ? setFamily("") : onBack?.()}>
      <ArrowLeft size={16} aria-hidden />{selected ? t("edit.tabNative") : zh ? "返回账户" : "Back to account"}
    </button>}
    {selected ? <>
      <h3>{labels[selected.key] ?? selected.label}</h3>
      {grid(selected.providers.map(meta => ({ key: meta.id, iconProviderId: meta.id, providers: [meta], label: meta.name })))}
    </> : <>
      {!!local.length && <><h3>{zh ? "本机登录" : "Local sign-in"}</h3>{grid(local)}</>}
      {!!remote.length && <>
        <h3>{zh ? "API 凭据" : "API credentials"}</h3>
        {grid(more ? remote : remote.slice(0, limit))}
        {remote.length > limit && <button type="button" className="qt-catalog-link" aria-expanded={more}
          onClick={() => setMore(!more)}>
          {more ? zh ? "收起" : "Show less" : zh ? "更多平台" : "More platforms"}
          {more ? <ChevronUp size={15} aria-hidden /> : <ChevronDown size={15} aria-hidden />}
        </button>}
      </>}
    </>}
  </section>;
}
