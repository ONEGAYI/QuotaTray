// 便携首启门控：portable.key 缺失时接管整个窗口，取得显式确认后才由
// 后端建钥（AGENTS.md 红线 §5）。正文只放「为什么 + 不要做什么」两行，
// 完整固定安全提示收进问号图标点击展开（InlineMd 渲染，字典值保持
// 文档原文）；倒计时锁定与清空配置确认共用同一交互语言（clearConfigView）。
import { CircleHelp, KeyRound, ShieldAlert } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { api } from "../api";
import { useLang } from "../i18n";
import {
  CLEAR_CONFIG_COUNTDOWN_SECONDS,
  resolveConfirmButton,
  stepCountdown,
} from "./clearConfigView";
import { Button, InlineMd } from "./ui";

/** 便携门控正文块：右上角问号，点击展开/收起完整说明，Esc 也可收起
 * （keydown 挂容器，焦点在面板内同样生效）。只用点击不用 hover 展开：
 * 面板占布局使卡片变高、居中布局令卡片上移，hover 展开会把图标移出
 * 鼠标热区而反复收起展开（闪烁）。问号自身的操作提示用纯文本
 * data-tooltip（不占布局无反馈回路），但按钮是 absolute 定位——气泡
 * 不能再包定位锚 span，直挂按钮并以按钮为锚。 */
function InfoDisclosure({
  label,
  tooltip,
  content,
  children,
}: {
  label: string;
  tooltip: string;
  content: ReactNode;
  children: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  return (
    <div
      className="qt-portable-gate-notice"
      onKeyDown={(e) => {
        if (e.key === "Escape") setOpen(false);
      }}
    >
      <button
        type="button"
        className="qt-gate-info-btn"
        aria-label={label}
        aria-expanded={open}
        data-tooltip={tooltip}
        onClick={() => setOpen((v) => !v)}
      >
        <CircleHelp size={16} aria-hidden="true" />
      </button>
      {children}
      {open && (
        <div className="qt-gate-info-panel" role="note">
          {content}
        </div>
      )}
    </div>
  );
}

export function PortableInitGate({ inProgress, onDone }: { inProgress: boolean; onDone: () => void }) {
  const { t } = useLang();
  const [acknowledged, setAcknowledged] = useState(false);
  const [remaining, setRemaining] = useState(CLEAR_CONFIG_COUNTDOWN_SECONDS);
  const [action, setAction] = useState<"confirm" | "cancel" | null>(null);
  const initializing = inProgress || action === "confirm";
  const busy = inProgress || action !== null;
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (remaining <= 0) return;
    const timer = setTimeout(() => setRemaining(stepCountdown(remaining)), 1000);
    return () => window.clearTimeout(timer);
  }, [remaining]);

  const confirm = async () => {
    if (!acknowledged || remaining > 0 || busy) return;
    setAction("confirm");
    setError(null);
    try {
      await api.confirmPortableInit();
      onDone();
    } catch (e) {
      setError(String(e));
    } finally {
      setAction(null);
    }
  };

  const cancel = async () => {
    setAction("cancel");
    setError(null);
    try {
      // 后端清理 WebView2 缓存后退出应用；invoke 层失败时恢复按钮
      // 并展示错误（否则双按钮永久锁死，用户只能杀进程）
      await api.cancelPortableInit();
    } catch (e) {
      setError(String(e));
      setAction(null);
    }
  };

  const button = resolveConfirmButton(remaining);

  return (
    // 根容器即拖拽区：确认页无标题栏，点击卡片外空白可拖动窗口；
    // Tauri 仅在事件目标本身带属性时拖拽，卡片内交互不受影响
    <div className="qt-portable-gate" data-tauri-drag-region>
      <section className="qt-portable-gate-card" role="alertdialog" aria-modal="true" aria-busy={initializing}>
        <header>
          <span className="qt-portable-gate-icon">
            <ShieldAlert size={26} aria-hidden="true" />
          </span>
          <h1>{t("portable.initTitle")}</h1>
        </header>
        <InfoDisclosure
          label={t("portable.infoLabel")}
          tooltip={t("portable.infoTooltip")}
          content={<InlineMd text={t("portable.noticeFull")} />}
        >
          <p>
            <InlineMd text={t("portable.noticeWhy")} />
          </p>
          <p>
            <InlineMd text={t("portable.noticeRule")} />
          </p>
        </InfoDisclosure>
        <p className="qt-portable-gate-hint">
          <KeyRound size={14} aria-hidden="true" />
          {t("portable.confirmHint")}
        </p>
        {error && <p className="qt-inline-error">{error}</p>}
        <label className="qt-portable-consent">
          <input type="checkbox" checked={acknowledged} disabled={busy}
            onChange={event => setAcknowledged(event.currentTarget.checked)} />
          {t("start.risk")}
        </label>
        <footer>
          <Button disabled={busy} onClick={() => void cancel()}>
            {t("portable.cancel")}
          </Button>
          <Button
            variant="danger"
            disabled={!acknowledged || button.locked || busy}
            onClick={() => void confirm()}
          >
            {initializing ? t("portable.initializing") : button.locked
              ? t("portable.confirmCountdown", { seconds: String(button.seconds) })
              : t("portable.confirm")}
          </Button>
        </footer>
      </section>
    </div>
  );
}
