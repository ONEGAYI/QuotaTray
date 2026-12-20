import { PrismSelect } from "./PrismSelect";
import { useQueryClient } from "@tanstack/react-query";
import { ArrowRight, Cloud, Monitor, Smartphone, BookOpen, CircleCheck, CloudAlert, CloudDownload, CloudUpload, LockKeyhole, Power, RefreshCw } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { api, type WebDavView } from "../api";
import { useLang, type TextKey } from "../i18n";
import { davError, SnapshotLogo, useSnapshotLabels, useWebDav } from "./DesktopQuotas";
import { GuideDialog } from "./GuideDialog";
import { resolveGuideDoc } from "./guideIndex";
import { Button, ConfirmDialog, DialogShell, SettingRow } from "./ui";

const nutstore = "https://dav.jianguoyun.com/dav/";
function SnapshotSummary({ rows, stale }: { rows: WebDavView["rows"]; stale: boolean }) {
  const { t, lang } = useLang();
  const labels = useSnapshotLabels(rows);
  const stamp = new Intl.DateTimeFormat(lang === "zh" ? "zh-CN" : "en-US", {
    year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", hourCycle: "h23",
  });
  return <div className="qt-dav-summary">
    <div className="qt-dav-columns">
      <span>{t(stale ? "dav.lastGood" : "dav.content")}</span>
      <span>{t("dav.sampleTime")}</span>
    </div>
    <ul>{rows.map(({ provider, windows, at, slot }, index) =>
      <li key={slot ?? index}>
        <SnapshotLogo provider={provider} />
        <span className="qt-dav-provider">{labels[index].title}</span>
        <span className="qt-dav-count">{t("dav.windows", { count: windows.length })}</span>
        <time dateTime={new Date(at).toISOString()}>{stamp.format(at)}</time>
      </li>)}</ul>
  </div>;
}

export function WebDavSettings({ mobile, initialPair, onPairOpened }: {
  mobile: boolean;
  initialPair?: boolean;
  onPairOpened?: () => void;
}) {
  const { lang, t } = useLang();
  const { data, isPending, isError } = useWebDav();
  const qc = useQueryClient();
  const [open, setOpen] = useState(false);
  const [edit, setEdit] = useState(false);
  const [custom, setCustom] = useState(false);
  const [guide, setGuide] = useState(false);
  const [stop, setStop] = useState(false);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<TextKey>();
  const [error, setError] = useState<string>();
  const feedback = useRef<HTMLParagraphElement>(null);
  useEffect(() => {
    if (message || error) feedback.current?.scrollIntoView?.({ block: "nearest" });
  }, [message, error]);
  const form = useRef<HTMLFormElement>(null);
  const doc = resolveGuideDoc("webdav", lang);
  const enabled = data?.enabled;
  const issue = error ?? (data?.error ? davError(data.error, t) : isError ? t("dav.local") : null);
  const hint = t(mobile ? "dav.mobile" : "dav.desktop");
  function reset() {
    setMessage(undefined);
    setError(undefined);
  }
  function start() {
    reset();
    setCustom(false);
    setEdit(!enabled);
    setOpen(true);
  }
  useEffect(() => {
    if (!initialPair || isPending) return;
    setEdit(!enabled);
    setOpen(true);
    onPairOpened?.();
  }, [initialPair, isPending, enabled, onPairOpened]);
  async function run(action: "test" | "enable" | "sync" | "disable") {
    if (busy) return;
    reset();
    setBusy(true);
    try {
      let view: WebDavView;
      if (action === "disable") {
        await api.webdavDisable();
        view = { enabled: false, rows: [], error: null };
        setOpen(false);
      } else if (action === "sync") {
        view = await api.webdavSync();
      } else {
        // 口令只从当前表单读入写专用 IPC，不进入 React Query 变量缓存。
        if (!form.current?.reportValidity()) return;
        const fields = new FormData(form.current);
        const field = (key: string) => String(fields.get(key) ?? "");
        view = await api.webdavConfigure({
          base: custom ? field("base").trim() : nutstore,
          user: field("user").trim(), password: field("password"), secret: field("secret"),
        }, action === "test");
        if (action === "test") {
          setMessage("dav.tested");
          return;
        }
        form.current?.reset();
        setEdit(false);
      }
      await qc.cancelQueries({ queryKey: ["webdav"] });
      qc.setQueryData(["webdav"], view);
      if (view.enabled) setMessage(view.rows.length ? (mobile ? "dav.received" : "dav.sent") : "dav.waiting");
    } catch (e) {
      setError(davError(e, t));
    } finally {
      setStop(false);
      setBusy(false);
    }
  }
  const close = () => { if (!busy) { setGuide(false); setOpen(false); } };
  const rows = data?.rows ?? [];
  const done = !busy && !issue && (message === "dav.sent" || message === "dav.received");
  const StatusIcon = issue ? CloudAlert : done ? CircleCheck : mobile ? CloudDownload : CloudUpload;
  const status: TextKey = busy ? "dav.working" : issue ? "dav.failed" : done ? message
    : rows.length === 0 ? "dav.awaiting" : mobile ? "dav.activePull" : "dav.activePush";
  const guideButton = doc && <Button variant="ghost" className="qt-dav-guide" icon={BookOpen}
    onClick={() => setGuide(true)}>{t("dav.guide")}</Button>;
  return <>
    <section className="qt-pref-sync">
      <div className="qt-pref-flow" aria-hidden="true">
        <Monitor size={23} /><ArrowRight size={15} /><Cloud size={22} />
        <ArrowRight size={15} /><Smartphone size={21} />
        <span><LockKeyhole size={14} />{t("dav.encrypted")}</span>
      </div>
      <SettingRow title={t("dav.title")} description={enabled ? t("dav.ready") + " · " + hint : hint} className="qt-dav-entry">
        <Button disabled={isPending} onClick={start}>{t(enabled ? "dav.manage" : "dav.configure")}</Button>
      </SettingRow>
      {doc && <Button variant="ghost" icon={BookOpen} onClick={() => setGuide(true)}>
        {lang === "zh" ? "坚果云教程" : "Nutstore guide"}
      </Button>}
    </section>
    {open && <DialogShell className={`qt-dialog-dav${edit ? "" : " qt-dav-manager"}`}
      title={t("dav.title")} description={edit ? hint : undefined} closeLabel={t("titlebar.close")} onClose={close}
      footer={<>
        {(!edit || data?.error === "local") &&
          <Button className="qt-dav-stop" variant="ghost" icon={Power} disabled={busy} onClick={() => setStop(true)}>{t("dav.disable")}</Button>}
        {edit && enabled && <Button variant="ghost" disabled={busy} onClick={() => { reset(); setEdit(false); }}>{t("common.cancel")}</Button>}
        {edit ? <Button disabled={busy} onClick={() => void run("test")}>{t("dav.test")}</Button>
          : <Button disabled={busy} onClick={() => { reset(); setEdit(true); }}>{t("dav.replace")}</Button>}
        <Button disabled={busy} variant="primary" icon={edit ? undefined : mobile ? RefreshCw : CloudUpload} onClick={() => void run(edit ? "enable" : "sync")}>
          {t(busy ? "dav.working" : edit ? (mobile ? "dav.pair" : "dav.enable") : (mobile ? "dav.pull" : "dav.push"))}
        </Button>
      </>}>
      <div className="qt-dav-stack">
        {edit && guideButton}
        {edit ? <form ref={form} className="qt-dav-stack" autoComplete="off" onSubmit={e => e.preventDefault()} onChange={reset}>
          <label className="qt-field"><span>{t("dav.service")}</span>
            <PrismSelect className="qt-select" disabled={busy} value={custom ? "other" : "nut"} onChange={e => {
              const next = e.target.value === "other";
              form.current?.reset();
              setCustom(next);
            }}>
              <option value="nut">{t("dav.nut")}</option><option value="other">{t("dav.other")}</option>
            </PrismSelect>
          </label>
          {custom && <label className="qt-field"><span>{t("dav.url")}</span>
            <input className="qt-input" type="url" name="base" required disabled={busy} placeholder="https://nas.example/dav/" />
          </label>}
          {(["user", "password", "secret"] as const).map(key => <label key={key} className="qt-field">
            <span>{t(`dav.${key}`)}</span>
            <input name={key} type={key === "user" ? "text" : "password"} autoComplete={key === "user" ? "off" : "new-password"}
              className="qt-input" spellCheck={false} autoCapitalize="none" required disabled={busy} />
          </label>)}
          <p>{t("dav.hint")}</p>
          <p className="qt-inline-warning">{t(mobile ? "dav.receive" : "dav.notice")}</p>
        </form> : <>
          <div className="qt-dav-overview">
            <div className="qt-dav-state" role="status">
              <span className={`qt-dav-symbol${issue ? " is-warning" : done ? " is-success" : ""}`}>
                <StatusIcon size={23} aria-hidden="true" />
              </span>
              <div>
                <h3>{t(status)}</h3>
                <div className="qt-dav-route"><span>{t(mobile ? "dav.toPhone" : "dav.fromDesktop")}</span>
                  <span><LockKeyhole size={12} aria-hidden="true" />{t("dav.encrypted")}</span>
                </div>
              </div>
            </div>
            {guideButton}
          </div>
          {rows.length > 0 && <SnapshotSummary rows={rows} stale={Boolean(issue)} />}
          {!rows.length && !issue && <p className="qt-dav-waiting">{t("dav.waiting")}</p>}
        </>}
        {edit && message && <p ref={feedback} role="status">{t(message)}</p>}
        {issue && !message && <p ref={feedback} role="alert" className="qt-inline-error">{issue}</p>}
      </div>
    </DialogShell>}
    {guide && doc && <GuideDialog lang={doc.lang} docKey={doc.key} onClose={() => setGuide(false)} />}
    <ConfirmDialog open={stop} title={t("dav.disable")} message={t("dav.stop")} pending={busy}
      confirmLabel={t("dav.confirm")} cancelLabel={t("common.cancel")} onClose={() => setStop(false)} onConfirm={() => void run("disable")} />
  </>;
}
