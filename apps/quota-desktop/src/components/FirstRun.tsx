import { Download, Monitor, Plus, ShieldCheck } from "lucide-react";
import { useLang } from "../i18n";
import { Button } from "./ui";
import { providerIconUrl, isLightLogo } from "./providerIcon";

interface FirstRunProps {
  mobile: boolean;
  onAdd: () => void;
  onSettings: () => void;
}

/** 只呈现可执行的起点，不创建演示条目，也不请求通知权限。 */
export function FirstRun({ mobile, onAdd, onSettings }: FirstRunProps) {
  const { t } = useLang();
  return (
    <section className="qt-first-run">
      <div className="qt-orbit" aria-hidden="true">
        <div className="qt-orbit-track" />
        <div className="qt-orbit-track is-cross" />
        {["claude","codex","deepseek","antigravity"].map((id) => (
          <span key={id} className="qt-orbit-chip" data-light={isLightLogo(id)}>
            <img src={providerIconUrl(id) ?? undefined} alt="" draggable={false}/>
          </span>
        ))}
        <div className="qt-crystal"><i /><b /></div>
      </div>
      <h1>{t(mobile ? "start.mobile" : "app.emptyTitle")}</h1>
      <p>{t(mobile ? "start.mobileHint" : "app.emptyHint")}</p>
      <div className="qt-start-actions">
        {mobile && <Button variant="primary" icon={Monitor} onClick={onSettings}>{t("start.pair")}</Button>}
        <Button variant={mobile ? "secondary" : "primary"} icon={Plus} onClick={onAdd}>
          {t(mobile ? "start.local" : "app.addAccount")}
        </Button>
        {!mobile && <Button icon={Download} onClick={onSettings}>{t("settings.importButton")}</Button>}
      </div>
      <small><ShieldCheck size={15} aria-hidden="true"/>{t("start.privacy")}</small>
    </section>
  );
}
