import { Check } from "lucide-react";
import { useState, useSyncExternalStore, type CSSProperties } from "react";
import { useLang } from "../i18n";
import { getAppearance, paletteKeys, palettes, setAppearance, subscribeAppearance } from "../themePreferences";
import { SegmentedControl } from "./ui";

export function AppearanceSettings({ theme, busy, onTheme }: {
  theme: string;
  busy: boolean;
  onTheme: (next: string) => void;
}) {
  const { t, lang } = useLang();
  const zh = lang === "zh";
  const name = zh ? 0 : 1;
  const { palette, motion, density, glow } = useSyncExternalStore(subscribeAppearance, getAppearance);
  const [saved, setSaved] = useState(true);
  const change = (patch: Parameters<typeof setAppearance>[0]) => setSaved(setAppearance(patch));
  const colors = zh ? "主题色谱" : "Colors";
  const mode = zh ? "明暗模式" : "Mode";
  const spacing = zh ? "界面密度" : "Density";
  const light = zh ? "光效强度" : "Light intensity";
  const movement = zh ? "动效" : "Motion";
  return <>
    <div className="qt-pref-hero">
      <div>
        <h3>{palettes[palette][name]}</h3>
        <p>{zh ? "外观更改即时保存" : "Appearance changes save automatically"}</p>
      </div>
      <span className="qt-pref-lens" aria-hidden="true" key={palette + motion} />
    </div>
    {!saved && <p role="alert" className="qt-inline-warning">{zh
      ? "本机存储不可用，外观仅在本次运行中生效。"
      : "Local storage is unavailable. Changes apply only to this session."}</p>}
    <h3 className="qt-pref-label">{colors}</h3>
    <div className="qt-pref-palette" role="group" aria-label={colors}>
      {paletteKeys.map(key => {
        const [, , base, accent, mint, gold] = palettes[key];
        return <button key={key} type="button" onClick={() => change({palette: key})}
          aria-pressed={palette === key}>
          <span className="qt-pref-chip" style={{
            "--qt-chip-base":base, "--qt-chip-accent":accent, "--qt-chip-mint":mint, "--qt-chip-gold":gold,
          } as CSSProperties}>
            {palette === key && <Check size={16} aria-hidden="true" />}
          </span>
          {palettes[key][name]}
        </button>;
      })}
    </div>
    <fieldset className="qt-pref-control" disabled={busy} aria-busy={busy}>
      <span>{mode}</span>
      <SegmentedControl ariaLabel={mode} value={theme} onChange={onTheme}
        options={[
          { value: "system", label: zh ? "系统" : "System" },
          { value: "light", label: t("settings.themeLight") },
          { value: "dark", label: t("settings.themeDark") },
        ]} />
    </fieldset>
    <div className="qt-pref-control">
      <span>{spacing}</span>
      <SegmentedControl ariaLabel={spacing} value={density}
        onChange={density => change({density})} options={[
          { value: "compact", label: zh ? "紧凑" : "Tight" },
          { value: "standard", label: zh ? "标准" : "Normal" },
          { value: "wide", label: zh ? "宽松" : "Roomy" },
        ]} />
    </div>
    <label className="qt-pref-control">
      <span>{light}</span>
      <span className="qt-pref-strength">
        <input type="range" min="0" max="100" step="5" value={glow} aria-label={light}
          onChange={e => change({ glow: e.currentTarget.valueAsNumber })} />
        <output>{glow}%</output>
      </span>
    </label>
    <div className="qt-pref-control">
      <span>{movement}</span>
      <SegmentedControl ariaLabel={movement} value={motion}
        onChange={motion => change({motion})} options={[
          { value: "spring", label: zh ? "回弹" : "Spring" },
          { value: "silk", label: zh ? "柔滑" : "Smooth" },
          { value: "still", label: zh ? "静止" : "Still" },
        ]} />
    </div>
    <p className="qt-pref-reduced">{zh ? "系统已启用减少动态效果" : "Reduced motion is enabled by your system"}</p>
  </>;
}
