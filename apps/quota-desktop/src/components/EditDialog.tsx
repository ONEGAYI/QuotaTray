// 添加/编辑对话框：native / template / script 三形态。
// 红线 3：key 框初始为空（占位符「已配置/未配置」），空 = 保持不变，永不回显明文。
// CodeMirror 编辑器经 theme prop 跟随主题三态解析结果（useTheme），
// 明暗两档由 @uiw/react-codemirror 内置主题提供。
import type { ReactCodeMirrorProps } from "@uiw/react-codemirror";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useEffect, useId, useMemo, useRef, useState, type MutableRefObject } from "react";
import { api, newEntryId } from "../api";
import { dataSummary } from "../display";
import { useLang, type TextKey } from "../i18n";
import { useNativeMetas } from "../queries";
import { useTheme } from "../theme";
import type {
  NativeMeta,
  PlanVariant,
  PrimaryMetric,
  PricingConfig,
  ProviderEntry,
  ProviderKind,
  QueryOutcome,
  TemplateErrorDto,
} from "../types";
import { Check, ChevronDown, Code2, FileJson, Layers, Play, ShieldCheck, SlidersHorizontal } from "lucide-react";
import { EditDialogSource, type EditorProps } from "./EditDialogSource";
import { PrismSelect } from "./PrismSelect";
import { NativeProviderPicker, PlatformIcon } from "./NativeProviderPicker";
import { AiAssistPanel } from "./AiAssistPanel";
import { PRESET_TEMPLATES, matchedPresetId, presetJsonOf, type PresetTemplate } from "./presetTemplates";
import { PricingSection } from "./PricingSection";
import { TemplateHelpCard } from "./TemplateHelpCard";
import { useMetricFallbackToast } from "./MetricFallbackToast";
import { isValidConsoleUrlInput } from "./providerCardView";
import { resolveSaveKeys } from "./editDialogView";
import { resolveGuideDoc } from "./guideIndex";
import { Button, ConfirmDialog, DialogBody, SegmentedControl, Switch } from "./ui";

import { GuideDialog } from "./GuideDialog";
import { lazyChunk } from "./ChunkErrorBoundary";

// 普通账户和「运营商信息」页不需要编辑器；进入代码子页才并行加载编辑器与对应语法。
function lazyEditor(loadSyntax: () => Promise<NonNullable<ReactCodeMirrorProps["extensions"]>>) {
  return lazyChunk(async () => {
    const [CodeMirrorModule, extensions] = await Promise.all([import("@uiw/react-codemirror"), loadSyntax()]);
    const CodeMirror = CodeMirrorModule.default;
    extensions.push(CodeMirrorModule.EditorView.lineWrapping);
    return (props: EditorProps) => (
      <CodeMirror {...props} extensions={extensions} height="clamp(210px, 31vh, 350px)" basicSetup={{ foldGutter: false, autocompletion: false }} />
    );
  });
}
const JsonEditor = lazyEditor(() => import("@codemirror/lang-json").then(({ json }) => [json()]));
const ScriptEditor = lazyEditor(() => import("@codemirror/lang-javascript").then(({ javascript }) => [javascript()]));

interface Props {
  open: boolean;
  initial: ProviderEntry | null; // null = 新增
  usageCurrency?: string;
  mobile?: boolean;
  closeGuard?: MutableRefObject<(() => void | false) | null>;
  onClose: () => void;
}

/** 默认示例脚本：与 examples/scripts/basic.js 同款最小闭环。 */
const DEFAULT_SCRIPT = `function request() {
  return {
    url: "{{baseUrl}}/v1/user/info",
    headers: { "Authorization": "Bearer {{apiKey}}" }
  };
}

function extract(resp) {
  return { remaining: resp.data.balance, unit: "CNY" };
}`;

/** 仅桌面客户端支持的官方/本地登录 provider（Android 端需即时禁用且隐藏凭据输入框）。 */
const DESKTOP_ONLY_NATIVE_IDS = new Set([
  "claude",
  "codex",
  "gemini",
  "antigravity",
  "grok",
]);

type Tab = "native" | "template" | "script";
/** template 分支的二级子页：运营商信息/计价模型 与 模板编辑。 */
type TemplateSub = "provider" | "template";
/** script 分支的二级子页：与 template 同构（运营商信息/计价模型 与 脚本编辑）。 */
type ScriptSub = "provider" | "script";

/** invoke 抛出的错误若为后端 reject 的 TemplateErrorDto 则还原形状，否则 null。 */
function toTemplateError(e: unknown): TemplateErrorDto | null {
  if (typeof e === "object" && e != null && "field" in e && "reason" in e) {
    return e as TemplateErrorDto;
  }
  return null;
}

const inputCls = "qt-input";
const labelCls = "qt-field-label";

export function EditDialog({ open, initial, usageCurrency, mobile = false, closeGuard, onClose }: Props) {
  const qc = useQueryClient();
  const { t, lang } = useLang();
  const natives = useNativeMetas();
  // 编辑会话基准快照（spec §7）：打开期间目录更新不重置草稿与选项——
  // metas 首次到达时冻结，重新打开编辑页才使用新目录；数据分叉时提示。
  const metasRef = useRef<NativeMeta[] | null>(null);
  if (!metasRef.current && natives.data) metasRef.current = natives.data;
  const frozenNatives = metasRef.current;
  const catalogUpdatedMidEdit = Boolean(
    frozenNatives && natives.data && frozenNatives !== natives.data,
  );
  const [tab, setTab] = useState<Tab>(
    initial?.kind.type === "template"
      ? "template"
      : initial?.kind.type === "script"
        ? "script"
        : "native",
  );
  // template 分支二级子页（切换一级页签不重置；默认先填运营商信息）
  const [templatePage, setTemplateSub] = useState<TemplateSub>("provider");
  // script 分支二级子页（语义同 template；默认先填运营商信息）
  const [scriptPage, setScriptSub] = useState<ScriptSub>("provider");
  const [wide, setWide] = useState(false);
  useEffect(() => {
    if (mobile || !window.matchMedia) return;
    const mq = window.matchMedia("(min-width: 850px)");
    const measure = () => setWide(mq.matches);
    measure();
    mq.addEventListener("change", measure);
    return () => mq.removeEventListener("change", measure);
  }, [mobile]);
  const templateSub = wide ? "template" : templatePage;
  const scriptSub = wide ? "script" : scriptPage;
  const zh = lang === "zh";
  const [picking, setPicking] = useState(false);
  const [discard, setDiscard] = useState(false);
  const [enabled, setEnabled] = useState(initial?.enabled ?? true);
  const [proxy, setProxy] = useState(initial?.use_proxy ?? false);
  const [advanced, setAdvanced] = useState(false);
  const [pricingDirty, setPricingDirty] = useState(false);
  const [name, setName] = useState(initial?.name ?? "");
  const [nativeProvider, setNativeProvider] = useState(
    initial?.kind.type === "native" ? initial.kind.provider : "",
  );
  const [planVariant, setPlanVariant] = useState<PlanVariant>(
    initial?.plan_variant ?? "auto",
  );
  const [preferAntigravityCli, setPreferAntigravityCli] = useState(
    initial?.prefer_antigravity_cli ?? false,
  );
  // 主度量展示偏好（spec #137）：三段控件读写，缺省 auto
  const [primaryMetric, setPrimaryMetric] = useState<PrimaryMetric>(
    initial?.primary_metric ?? "auto",
  );
  const [templateJson, setTemplateJson] = useState(() => {
    if (initial?.kind.type !== "template") return presetJsonOf("custom");
    const { type: _type, ...rest } = initial.kind;
    return JSON.stringify(rest, null, 2);
  });
  const [scriptCode, setScriptCode] = useState(
    initial?.kind.type === "script" ? initial.kind.code : DEFAULT_SCRIPT,
  );
  const [scriptInsecure, setScriptInsecure] = useState(
    initial?.kind.type === "script" ? (initial.kind.allowInsecure ?? false) : false,
  );
  const [baseUrl, setBaseUrl] = useState(initial?.base_url ?? "");
  const [consoleUrl, setConsoleUrl] = useState(initial?.console_url ?? "");
  const [apiKey, setApiKey] = useState("");
  const [apiKey2, setApiKey2] = useState("");
  const credential2Id = useId();
  const [guideOpen, setGuideOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // id 在打开期间保持稳定（新增时生成一次）
  const id = useMemo(() => initial?.id ?? newEntryId(), [initial]);
  const changedPlatform = !!initial && (initial.kind.type !== tab ||
    (initial.kind.type === "native" && initial.kind.provider !== nativeProvider));
  const configured = !changedPlatform && Boolean(initial?.api_key_enc);
  const configured2 = !changedPlatform && Boolean(initial?.api_key2_enc);

  // 峰谷定价：ref 收集（PricingSection 内聚草稿态，mount/变更时上报）
  const pricingRef = useRef<PricingConfig | undefined>(undefined);
  const initialTab =
    initial?.kind.type === "template"
      ? "template"
      : initial?.kind.type === "script"
        ? "script"
        : "native";
  const availableNativeMetas = useMemo(
    () =>
      (frozenNatives ?? natives.data ?? []).filter(
        (meta) =>
          !mobile ||
          !meta.uses_cli_credentials ||
          (initial?.kind.type === "native" && initial.kind.provider === meta.id),
      ),
    [initial, mobile, frozenNatives, natives.data],
  );
  const selectedNativeMeta = useMemo(() => {
    if (tab !== "native") return null;
    return availableNativeMetas.find((m) => m.id === nativeProvider) ?? null;
  }, [availableNativeMetas, tab, nativeProvider]);
  const isAntigravity = tab === "native" && (selectedNativeMeta?.id ?? nativeProvider) === "antigravity";
  const desktopNativeCred =
    tab === "native" &&
    (Boolean(selectedNativeMeta?.uses_cli_credentials) ||
      DESKTOP_ONLY_NATIVE_IDS.has(nativeProvider));
  const mobileNativePolicyPending =
    mobile && tab === "native" && Boolean(nativeProvider) && !selectedNativeMeta;
  const mobileCliUnsupported = mobile && desktopNativeCred;
  // 双凭据 native 平台（如阿里云余额：api_key=AccessKey ID、api_key2=Secret）
  const nativeKey2Required = tab === "native" && Boolean(selectedNativeMeta?.uses_api_key2);
  // 指引文档按 UI 语言解析（请求语言文件缺失时回退另一语言，guideDocs 纯函数）
  const guideDocId = tab === "native" ? (selectedNativeMeta?.id ?? nativeProvider) : "";
  const guideDoc = guideDocId ? resolveGuideDoc(guideDocId, lang) : null;
  const selectedPreset = (
    usageCurrency
      ? selectedNativeMeta?.pricing_by_currency?.[usageCurrency.trim().toUpperCase()]
      : undefined
  ) ?? selectedNativeMeta?.pricing ?? null;

  const choosing = tab === "native" && (!nativeProvider || picking);
  const original = useRef({ scriptCode, templateJson });
  const dirty = pricingDirty || !!apiKey || !!apiKey2 || name !== (initial?.name ?? "") ||
    enabled !== (initial?.enabled ?? true) || proxy !== (initial?.use_proxy ?? false) ||
    primaryMetric !== (initial?.primary_metric ?? "auto") ||
    preferAntigravityCli !== (initial?.prefer_antigravity_cli ?? false) ||
    planVariant !== (initial?.plan_variant ?? "auto") ||
    nativeProvider !== (initial?.kind.type === "native" ? initial.kind.provider : "") ||
    consoleUrl !== (initial?.console_url ?? "") || baseUrl !== (initial?.base_url ?? "") ||
    scriptInsecure !== (initial?.kind.type === "script" && !!initial.kind.allowInsecure) ||
    scriptCode !== original.current.scriptCode || templateJson !== original.current.templateJson ||
    (!!initial && tab !== initialTab);

  const save = useMutation({
    networkMode: "always",
    mutationFn: async () => {
      setError(null);
      const trimmedName = name.trim();
      // 名称字段在「运营商与模型」子页，停留编辑子页时校验失败带回现场
      if (!trimmedName) {
        if (tab === "template") setTemplateSub("provider");
        if (tab === "script") setScriptSub("provider");
        throw new Error(t("edit.nameRequired"));
      }
      if (mobileCliUnsupported) {
        throw new Error(
          isAntigravity ? t("edit.mobileClientUnsupported") : t("edit.mobileCliUnsupported"),
        );
      }
      if (mobileNativePolicyPending) throw new Error(t("edit.mobilePolicyLoading"));
      // 控制台直达覆盖：scheme 校验与后端 open_console_url 白名单同口径；
      // 字段渲染在「运营商与模型」子页，停留编辑子页时校验失败带回现场
      if (!isValidConsoleUrlInput(consoleUrl)) {
        setAdvanced(true);
        if (tab === "template") setTemplateSub("provider");
        if (tab === "script") setScriptSub("provider");
        throw new Error(t("edit.consoleUrlInvalid"));
      }
      let kind: ProviderKind;
      if (tab === "native") {
        if (!nativeProvider) throw new Error(t("edit.nativeRequired"));
        if (changedPlatform && !desktopNativeCred && (!apiKey.trim() || (nativeKey2Required && !apiKey2.trim()))) {
          throw new Error(zh ? "更换平台后，请填写新平台所需的凭据。" : "Enter the credentials required by the new provider.");
        }
        kind = { type: "native", provider: nativeProvider };
      } else if (tab === "script") {
        // 保存前干跑校验（假变量替换 + request() 产物形状），错误带字段定位
        const configJson = JSON.stringify({
          code: scriptCode,
          allowInsecure: scriptInsecure,
        });
        try {
          await api.validateScript(configJson);
        } catch (e) {
          // 脚本错误属「查询脚本」子页，把用户带过去看现场
          setScriptSub("script");
          const dto = toTemplateError(e);
          throw new Error(
            dto
              ? dto.field === "(json)"
                ? t("edit.jsonError", { msg: dto.reason })
                : t("edit.fieldError", { field: dto.field, reason: dto.reason })
              : String(e),
          );
        }
        kind = { type: "script", code: scriptCode, allowInsecure: scriptInsecure };
      } else {
        // 保存前先静态校验（结构 + 规则），错误带字段定位
        try {
          await api.validateTemplate(templateJson);
        } catch (e) {
          // 模板字段错误属「设置模板」子页，把用户带过去看现场
          setTemplateSub("template");
          const dto = toTemplateError(e);
          throw new Error(
            dto
              ? dto.field === "(json)"
                ? t("edit.jsonError", { msg: dto.reason })
                : t("edit.fieldError", { field: dto.field, reason: dto.reason })
              : String(e),
          );
        }
        let parsed: unknown;
        try {
          parsed = JSON.parse(templateJson);
        } catch {
          setTemplateSub("template");
          throw new Error(t("edit.templateJsonError"));
        }
        kind = { ...(parsed as object), type: "template" } as ProviderKind;
      }
      const entry: ProviderEntry = {
        id,
        name: trimmedName,
        kind,
        enabled,
        api_key_enc: undefined, // 后端忽略；密文由 key 策略维护
        // template/script 采表单值；native 条目无表单，保留既有值（native 查询不消费它）
        base_url:
          tab === "template" || tab === "script"
            ? (baseUrl.trim() || undefined)
            : initial?.base_url,
        // 控制台直达覆盖（全形态同字段）：空 = 清除覆盖回退预置
        console_url: consoleUrl.trim() || undefined,
        pricing: pricingRef.current,
        // 智谱系订阅套餐的限额窗口声明；非订阅平台后端忽略
        plan_variant: planVariant,
        // 主度量展示偏好（摘要位优先度量；后端随条目整体落盘，auto 省略）
        primary_metric: primaryMetric,
        prefer_antigravity_cli: isAntigravity && preferAntigravityCli,
        use_proxy: isAntigravity ? initial?.use_proxy : proxy,
      };
      // 保存键策略收敛于 editDialogView（契约测试锁定）：空 = 保持不变；
      // CLI 凭据型与非双凭据 native 平台永不写 key（残留输入不落 vault）
      const { saveKey, saveKey2 } = resolveSaveKeys({
        tab,
        usesCliCredentials: desktopNativeCred,
        usesApiKey2: nativeKey2Required,
        apiKey,
        apiKey2,
      });
      await api.upsertProvider(entry, saveKey, saveKey2);
    },
    onSuccess: () => {
      // 立即更新列表；额度查询由后端配置广播统一替换，避免同次保存重复查询。
      void qc.invalidateQueries({ queryKey: ["providers"] });
      onClose();
    },
    onError: (e) => setError(e instanceof Error ? e.message : String(e)),
  });

  const requestClose = (): false | void => {
    if (save.isPending) return false;
    if (picking) setPicking(false);
    else if (dirty) setDiscard(true);
    else return onClose();
    return false;
  };
  useEffect(() => {
    if (!closeGuard) return;
    closeGuard.current = requestClose;
    return () => { closeGuard.current = null; };
  });
  useEffect(() => {
    if (!error) return;
    const form = document.getElementById("provider-edit-form");
    const target = error === t("edit.nameRequired") ? ".qt-edit-basics input"
      : error === t("edit.consoleUrlInvalid") ? ".qt-advanced input" : ".qt-inline-error";
    form?.querySelector<HTMLElement>(target)?.focus();
  }, [error, t]);

  if (!open) return null;

  // 以下字段/区块被 template 与 native/script 两类分支复用，抽出避免重复
  const nameField = (
    <label className="qt-field">
      <span>{t("edit.name")}</span>
      <input
        value={name}
        onChange={(event) => setName(event.target.value)}
        placeholder={t("edit.namePlaceholder")}
        className={inputCls}
      />
    </label>
  );
  const baseUrlField = (
    <label className="qt-field">
      <span className={labelCls}>{t("edit.baseUrl")}</span>
      <input
        value={baseUrl}
        onChange={(event) => setBaseUrl(event.target.value)}
        placeholder="https://api.example.com"
        className={inputCls}
      />
    </label>
  );
  // 控制台直达覆盖（native 显示预置值作 placeholder；模板/脚本无预置）
  const consoleInput = (
    <label className="qt-field">
      <span className={labelCls}>{t("edit.consoleUrl")}</span>
      <small>{t("edit.consoleUrlHint")}</small>
      <input
        value={consoleUrl}
        onChange={(event) => setConsoleUrl(event.target.value)}
        placeholder={
          tab === "native" ? (selectedNativeMeta?.console_url ?? "https://") : "https://"
        }
        className={inputCls}
      />
    </label>
  );
  const proxyLabel = zh ? "使用代理" : "Use proxy";
  const enabledLabel = zh ? "启用账户" : "Enable account";
  const consoleUrlField = (
    <section className="qt-advanced">
      <button type="button" aria-expanded={advanced} onClick={() => setAdvanced(!advanced)}>
        <SlidersHorizontal size={16} aria-hidden />{zh ? "更多设置" : "More settings"}
        <ChevronDown size={16} aria-hidden />
      </button>
      {advanced && <div>
        {consoleInput}
        {!isAntigravity && <div>{proxyLabel}<Switch label={proxyLabel} checked={proxy} onChange={setProxy} /></div>}
        <div>{enabledLabel}<Switch label={enabledLabel} checked={enabled} onChange={setEnabled} /></div>
      </div>}
    </section>
  );
  // 主度量展示偏好（spec #137 T-23）：展示相关区，位于凭据与查询配置
  // （baseUrl/控制台直达）之后、峰谷定价之前——三段 SegmentedControl
  // 读写条目 primary_metric，缺省 auto；全形态（native/模板/脚本）同字段
  const primaryMetricField = (
    <div className="qt-field">
      <span className={labelCls}>{t("edit.primaryMetric")}</span>
      <SegmentedControl
        value={primaryMetric}
        compact
        options={[
          { value: "auto", label: t("edit.primaryMetricAuto") },
          { value: "percent", label: t("edit.primaryMetricPercent") },
          { value: "amount", label: t("edit.primaryMetricAmount") },
        ]}
        onChange={setPrimaryMetric}
      />
      <small className="qt-field-hint">{t("edit.primaryMetricHint")}</small>
    </div>
  );
  const credentialField = (
    <label className="qt-field">
      <span>{t("edit.apiKey")}</span>
      <small>{changedPlatform
        ? (zh ? "更换平台或查询方式后，不会沿用旧凭据。" : "Changing provider or query type does not carry over credentials.")
        : t("edit.apiKeyHint")}</small>
      <input
        type="password"
        value={apiKey}
        onChange={(event) => setApiKey(event.target.value)}
        autoComplete="new-password"
        placeholder={configured ? t("edit.keyConfigured") : t("edit.keyMissing")}
        className={inputCls}
      />
    </label>
  );
  // 第二凭据槽（{{apiKey2}}）：template/script 引用变量时选填；native 双凭据
  // 平台（uses_api_key2，如阿里云余额的 AccessKey Secret）必填，并在 hint 行
  // 内提供「配置指引」行内链接（指引正是教如何配这对凭据）。
  // 与主 key 同红线——空 = 保持不变，永不回显
  const credential2Field = (
    <div className="qt-field">
      <label htmlFor={credential2Id}>{t("edit.apiKey2")}</label>
      <small>{t("edit.apiKey2Hint")}</small>
      {tab === "native" && guideDoc && !(mobile && isAntigravity) && (
        <small className="qt-guide-entry">
          <button
            type="button"
            className="qt-guide-link"
            onClick={() => setGuideOpen(true)}
          >
            {t("edit.guideButton")}
          </button>
        </small>
      )}
      <input
        type="password"
        id={credential2Id}
        value={apiKey2}
        onChange={(event) => setApiKey2(event.target.value)}
        autoComplete="new-password"
        placeholder={
          configured2
            ? t("edit.keyConfigured")
            : nativeKey2Required
              ? t("edit.key2Required")
              : t("edit.key2Optional")
        }
        className={inputCls}
      />
    </div>
  );
  // CLI 凭据型 / 本机客户端型平台（订阅类）：凭据查询时读本机官方 CLI 或客户端，
  // 以提示卡替代 key 输入框（apiKey 恒空，保存走「空=保持」路径）；
  // 移动端元数据尚未就绪时同样阻止渲染普通密码框。
  const cliCredentialField = (
    <div className="qt-field">
      <span>{t("edit.apiKey")}</span>
      <small>
        {isAntigravity
          ? t("edit.antigravityCredentialHint")
          : desktopNativeCred
            ? t("edit.cliCredentialHint")
            : t("edit.mobilePolicyLoading")}
      </small>
      {!isAntigravity && desktopNativeCred && (
        <small className="qt-cli-bridge-hint">{t("edit.cliCredentialBridgeHint")}</small>
      )}
      {tab === "native" && guideDoc && !(mobile && isAntigravity) && (
        <small className="qt-guide-entry">
          <button
            type="button"
            className="qt-guide-link"
            onClick={() => setGuideOpen(true)}
          >
            {t("edit.guideButton")}
          </button>
        </small>
      )}
    </div>
  );
  const antigravitySourceField = isAntigravity && !mobile && (
    <label className="qt-field">
      <span>{t("edit.antigravityQuotaSource")}</span>
      <PrismSelect
        value={preferAntigravityCli ? "cli" : "desktop"}
        onChange={(event) => setPreferAntigravityCli(event.target.value === "cli")}
        className={`${inputCls} qt-select`}
      >
        <option value="desktop">{t("edit.antigravitySourceDesktop")}</option>
        <option value="cli">{t("edit.antigravitySourceCli")}</option>
      </PrismSelect>
      {preferAntigravityCli && (
        <small className="qt-field-hint">{t("edit.antigravitySourceCliHint")}</small>
      )}
    </label>
  );
  const pricingSection = (
    <>
      {catalogUpdatedMidEdit && (
        <p className="qt-hint">{t("edit.catalogUpdatedHint")}</p>
      )}
      <details className="qt-price-fold">
        <summary>{t("pricing.section")}<ChevronDown size={16} aria-hidden /></summary>
        <PricingSection
          onEdit={() => setPricingDirty(true)}
          key={`${tab}:${nativeProvider}`}
          preset={selectedPreset}
          customModels={selectedNativeMeta?.custom_models ?? []}
          initial={tab === initialTab ? initial?.pricing : undefined}
          onChange={(pricing) => {
            pricingRef.current = pricing;
          }}
        />
      </details>
    </>
  );

  return (
    <DialogBody
      footer={
        <>
          {choosing && <span className="qt-catalog-note"><ShieldCheck size={16} aria-hidden />
            {zh ? "凭据只写入，不回显" : "Credentials are write-only"}
          </span>}
          <Button onClick={requestClose} disabled={save.isPending}>{t("common.cancel")}</Button>
          {!choosing && <Button icon={Check}
            variant="primary"
            type="submit"
            form="provider-edit-form"
            disabled={save.isPending || mobileCliUnsupported || mobileNativePolicyPending}
          >
            {save.isPending ? t("common.saving") : t("common.save")}
          </Button>}
        </>
      }
    >
      <div className="qt-segmented qt-edit-tabs">
        {(["native", "template", "script"] as Tab[]).map((tabId) => (
          <button
            type="button"
            key={tabId}
            aria-pressed={tab === tabId}
            onClick={() => {
              if (tab !== tabId) { setApiKey(""); setApiKey2(""); }
              setError(null); setPicking(false); setTab(tabId);
            }}
          >
            {tabId === "native" ? <Layers size={16} aria-hidden /> : tabId === "template"
              ? <FileJson size={16} aria-hidden /> : <Code2 size={16} aria-hidden />}
            {tabId === "native"
              ? t("edit.tabNative")
              : tabId === "template"
                ? t("edit.tabTemplate")
                : t("edit.tabScript")}
          </button>
        ))}
      </div>

      <ConfirmDialog open={discard}
        title={zh ? "放弃未保存的更改？" : "Discard unsaved changes?"}
        message={zh ? "本次填写的内容将丢失，已保存的账户不会改变。" : "This draft will be lost. Saved accounts won’t change."}
        confirmLabel={zh ? "放弃更改" : "Discard changes"}
        cancelLabel={zh ? "继续编辑" : "Keep editing"}
        onConfirm={onClose} onClose={() => setDiscard(false)} />
      {choosing && (availableNativeMetas.length ? <NativeProviderPicker
        mobile={mobile} metas={availableNativeMetas}
        onBack={nativeProvider ? () => setPicking(false) : undefined}
        onChange={meta => {
          setPicking(false);
          if (meta.id !== nativeProvider) {
            if (!name.trim() || name === selectedNativeMeta?.name) setName(meta.name);
            setNativeProvider(meta.id);
            setApiKey(""); setApiKey2("");
            setPlanVariant("auto");
          }
        }}
      /> : natives.isLoading ? <p role="status">{t("app.loading")}</p>
        : <Button onClick={() => void natives.refetch()}>{t("card.retry")}</Button>)}
      {(!choosing || nativeProvider) && <form
        hidden={choosing}
        data-split={wide && tab !== "native"}
        id="provider-edit-form"
        className="qt-edit-form"
        onSubmit={(event) => {
          event.preventDefault();
          if (!save.isPending) save.mutate();
        }}
      >
        {tab === "template" && (
          <div className="qt-edit-subtabs">
            <SegmentedControl
              value={templateSub}
              compact
              options={[
                { value: "provider", label: t("edit.subProvider") },
                { value: "template", label: t("edit.subTemplate") },
              ]}
              onChange={setTemplateSub}
            />
          </div>
        )}

        {tab === "script" && (
          <div className="qt-edit-subtabs">
            <SegmentedControl
              value={scriptSub}
              compact
              options={[
                { value: "provider", label: t("edit.subProvider") },
                { value: "script", label: t("edit.subScript") },
              ]}
              onChange={setScriptSub}
            />
          </div>
        )}

        {tab === "template" ? (
          <>
            {/* 子页「运营商与模型」：CSS 隐藏切换（不卸载）——
                PricingSection 内聚草稿态，卸载重挂会丢未保存的定价改动；
                容器自带 grid gap（qt-edit-subpage），否则内部元素失去
                form grid 的行距退化为零间距堆叠 */}
            <div
              className={`qt-edit-subpage ${templateSub === "provider" || wide ? "" : "qt-hidden"}`}
            >
              <div className="qt-field-card">
                <div className="qt-edit-basics">{nameField}</div>
                {baseUrlField}
                {credentialField}
                {credential2Field}
              </div>
              {consoleUrlField}
              {primaryMetricField}
              {pricingSection}
            </div>
            {/* 子页「设置模板」：条件渲染——内部校验/试查结论允许丢失，
                避免 CodeMirror 挂在隐藏容器的测量问题 */}
            {templateSub === "template" && (
              <TemplateForm
                providerName={name}
                templateJson={templateJson}
                setTemplateJson={setTemplateJson}
                baseUrl={baseUrl}
                apiKey={apiKey}
                apiKey2={apiKey2}
                entryId={initial?.id ?? null}
                mobile={mobile}
                primaryMetric={primaryMetric}
              />
            )}
          </>
        ) : tab === "script" ? (
          <>
            {/* 子页「运营商与模型」：与 template 同构——CSS 隐藏切换（不卸载）
                保住 PricingSection 草稿态；容器自带 grid gap（qt-edit-subpage） */}
            <div
              className={`qt-edit-subpage ${scriptSub === "provider" || wide ? "" : "qt-hidden"}`}
            >
              <div className="qt-field-card">
                <div className="qt-edit-basics">{nameField}</div>
                {baseUrlField}
                {credentialField}
                {credential2Field}
              </div>
              {consoleUrlField}
              {primaryMetricField}
              {pricingSection}
            </div>
            {/* 子页「查询脚本」：条件渲染——校验/试查结论允许丢失，
                避免 CodeMirror 挂在隐藏容器的测量问题 */}
            {scriptSub === "script" && (
              <ScriptForm
                providerName={name}
                code={scriptCode}
                setCode={setScriptCode}
                allowInsecure={scriptInsecure}
                setAllowInsecure={setScriptInsecure}
                baseUrl={baseUrl}
                apiKey={apiKey}
                apiKey2={apiKey2}
                entryId={initial?.id ?? null}
                mobile={mobile}
                primaryMetric={primaryMetric}
              />
            )}
          </>
        ) : (
          <>
            <div className="qt-field-card">
              <div className="qt-edit-basics">
                {nameField}

                <div className="qt-field">
                  <span>{t("edit.platform")}</span>
                  <button type="button" className="qt-native-picker-trigger" onClick={() => setPicking(true)}>
                    <span className="qt-native-picker-value">
                      <PlatformIcon id={nativeProvider} />
                      <span>{selectedNativeMeta?.name ?? nativeProvider}</span>
                    </span>
                    <ChevronDown size={16} aria-hidden />
                  </button>
                  {mobileCliUnsupported ? (
                    <p className="qt-inline-warning">
                      {isAntigravity
                        ? t("edit.mobileClientUnsupported")
                        : t("edit.mobileCliUnsupported")}
                    </p>
                  ) : mobileNativePolicyPending ? (
                    <p className="qt-inline-warning">{t("edit.mobilePolicyLoading")}</p>
                  ) : null}
                </div>

                {selectedNativeMeta?.supports_plan_variant && (
                  <label className="qt-field">
                    <span>{t("edit.planVariant")}</span>
                    <PrismSelect
                      value={planVariant}
                      onChange={(event) => setPlanVariant(event.target.value as PlanVariant)}
                      className={`${inputCls} qt-select`}
                    >
                      <option value="auto">{t("edit.planVariantAuto")}</option>
                      <option value="no_weekly">{t("edit.planVariantNoWeekly")}</option>
                      <option value="weekly">{t("edit.planVariantWeekly")}</option>
                    </PrismSelect>
                  </label>
                )}
              </div>

              {desktopNativeCred || mobileNativePolicyPending
                ? cliCredentialField
                : credentialField}
              {nativeKey2Required && credential2Field}
            </div>
            {antigravitySourceField}
            {consoleUrlField}
            {primaryMetricField}
            {pricingSection}
          </>
        )}

        {error && <p role="alert" tabIndex={-1} className="qt-inline-error">{error}</p>}
      </form>}
      {guideOpen && guideDoc && (
        <GuideDialog lang={guideDoc.lang} docKey={guideDoc.key} onClose={() => setGuideOpen(false)} />
      )}
    </DialogBody>
  );
}

// 校验与试查各自绑定启动时的草稿。凭据不放入 query key、mutation 参数或提示。
function useDraftProbe(kind: "template" | "script", source: string, {
  apiKey, apiKey2, baseUrl, primaryMetric,
}: { apiKey: string; apiKey2: string; baseUrl: string; primaryMetric: PrimaryMetric }) {
  const { t } = useLang();
  const [validation, setValidation] = useState<string | null>(null);
  const [validating, setValidating] = useState(false);
  const [testResult, setTestResult] = useState<QueryOutcome | null>(null);
  const [testing, setTesting] = useState(false);
  const fallbackToast = useMetricFallbackToast(primaryMetric, testResult?.data ?? []);
  const revision = useRef(0);
  useEffect(() => {
    revision.current += 1;
    setValidation(null);
    setTestResult(null);
    setTesting(false);
    setValidating(false);
  }, [source, apiKey, apiKey2, baseUrl]);

  async function validate() {
    const current = revision.current;
    setValidating(true);
    setValidation(null);
    try {
      await (kind === "template" ? api.validateTemplate : api.validateScript)(source);
      if (current === revision.current) setValidation("");
    } catch (e) {
      if (current !== revision.current) return;
      const dto = toTemplateError(e);
      setValidation(!dto ? String(e) : dto.field === "(json)"
        ? t("edit.jsonError", { msg: dto.reason })
        : t("edit.fieldError", { field: dto.field, reason: dto.reason }));
    } finally {
      if (current === revision.current) setValidating(false);
    }
  }

  async function test() {
    const current = revision.current;
    setTesting(true);
    setTestResult(null);
    fallbackToast.reopen();
    try {
      const result = await (kind === "template" ? api.testTemplate : api.testScript)(
        source, apiKey.trim() || null, baseUrl.trim() || null, apiKey2.trim() || null,
      );
      if (current === revision.current) setTestResult(result);
    } catch (e) {
      if (current === revision.current) setTestResult({
        ok: false, data: null, error: { kind: "deterministic", message: String(e) }, at: null,
      });
    } finally {
      if (current === revision.current) setTesting(false);
    }
  }

  return { validate, validating, validateOk: validation === "", validateMsg: validation || null,
    test, testing, testResult, fallbackToast };
}

/** 模板形态：预设模板 + JSON 编辑器 + 校验/试查 + 编写说明。 */
function TemplateForm(props: {
  providerName: string;
  templateJson: string;
  setTemplateJson: (v: string) => void;
  /** 试查只读取值（输入框在「运营商与模型」子页） */
  baseUrl: string;
  apiKey: string;
  apiKey2: string;
  /** 编辑已保存条目时的 id（新增为 null）：诊断包携带供 assist test 端测 */
  entryId: string | null;
  mobile: boolean;
  /** 主度量偏好（对话框草稿态，T-23 控件接线）：试查反馈区 dataSummary
   *  分档（T-24）与回退警告 toast 判据（spec #137 T-23）共用同一来源
   *  （primary_metric，缺省 auto）——草稿值优先于已保存值，控件改动即时生效 */
  primaryMetric: PrimaryMetric;
}) {
  const { t, lang } = useLang();
  const theme = useTheme();
  const [assistOpen, setAssistOpen] = useState(false);
  const activePreset = matchedPresetId(props.templateJson);
  const presetLabels: Record<PresetTemplate["id"], TextKey> = {
    custom: "edit.preset.custom",
    balance: "edit.preset.balance",
    site: "edit.preset.site",
    credits: "edit.preset.credits",
    windows: "edit.preset.windows",
    newapi: "edit.preset.newapi",
    micu: "edit.preset.micu",
  };

  const { validate, validating, validateOk, validateMsg, test, testing, testResult, fallbackToast } =
    useDraftProbe("template", props.templateJson, props);

  return (
    <div className="qt-template-form">
      {/"allowInsecure"\s*:\s*true/.test(props.templateJson) && (
        <p className="qt-inline-warning">{t("edit.insecureWarn")}</p>
      )}
      <div className="qt-field">
        <span className={labelCls}>{t("edit.presetLabel")}</span>
        <div className="qt-template-presets" role="group" aria-label={t("edit.presetLabel")}>
          {PRESET_TEMPLATES.map((preset) => (
            <button
              key={preset.id}
              type="button"
              aria-pressed={activePreset === preset.id}
              onClick={() => {
                props.setTemplateJson(preset.json);
              }}
            >
              {t(presetLabels[preset.id])}
            </button>
          ))}
        </div>
        <small className="qt-field-hint">{t("edit.presetHint")}</small>
      </div>

      <EditDialogSource
        Editor={JsonEditor}
        kind="template"
        value={props.templateJson}
        onChange={props.setTemplateJson}
        theme={theme}
        validate={validate}
        validating={validating}
      />

      <div className="qt-template-actions">
        <Button icon={Play} type="button" onClick={() => void test()} disabled={testing}>
          {testing ? t("edit.testing") : t("edit.test")}
        </Button>
        {!props.mobile && <Button type="button" aria-expanded={assistOpen} onClick={() => setAssistOpen((open) => !open)}>
          <span className="qt-ai-placeholder-icon" aria-hidden="true">AI</span>
          {t("edit.ai.open")}
        </Button>}
        {validateOk && !validateMsg && (
          <span className="qt-text-success">{t("edit.validated")}</span>
        )}
      </div>

      <small className="qt-field-hint">{t("edit.helpTip")}</small>
      {validateMsg && <p role="alert" className="qt-inline-error">{validateMsg}</p>}

      {testResult && (
        <div className="qt-template-result" role="status">
          {testResult.ok ? (
            <div>
              <p className="qt-text-success">{t("edit.testOk")}</p>
              {(testResult.data ?? []).map((d, i) => (
                <p key={i}>
                  {d.plan_name ? `${d.plan_name} · ` : ""}
                  {dataSummary(d, lang, props.primaryMetric)}
                </p>
              ))}
              {/* 回退警告（spec #137 T-23）：偏好与窗口数据形态不符时点名
                  窗口，右对齐不自动消失，供对照试查结果逐窗口看 */}
              {fallbackToast.node}
            </div>
          ) : (
            <p className={testResult.error?.kind === "transient" ? "qt-text-subdued" : "qt-text-danger"}>
              {testResult.error?.message}
            </p>
          )}
        </div>
      )}

      {!props.mobile && assistOpen && (
        <AiAssistPanel
          mode="template"
          providerName={props.providerName}
          baseUrl={props.baseUrl}
          draft={props.templateJson}
          entryId={props.entryId}
          validationMessage={validateMsg}
          testError={testResult?.ok ? null : testResult?.error?.message}
          onClose={() => setAssistOpen(false)}
        />
      )}

      <TemplateHelpCard />
    </div>
  );
}

/** 脚本形态：JS 编辑器 + allowInsecure + 校验/试查（镜像 TemplateForm 骨架；
 *  baseUrl 输入框在「运营商与模型」子页，此处只读接收）。 */
function ScriptForm(props: {
  providerName: string;
  code: string;
  setCode: (v: string) => void;
  allowInsecure: boolean;
  setAllowInsecure: (v: boolean) => void;
  baseUrl: string;
  apiKey: string;
  apiKey2: string;
  /** 编辑已保存条目时的 id（新增为 null）：诊断包携带供 assist test 端测 */
  entryId: string | null;
  mobile: boolean;
  /** 主度量偏好（对话框草稿态，T-23 控件接线）：试查反馈区 dataSummary
   *  分档（T-24）与回退警告 toast 判据（spec #137 T-23）共用同一来源
   *  （primary_metric，缺省 auto）——草稿值优先于已保存值，控件改动即时生效 */
  primaryMetric: PrimaryMetric;
}) {
  const { t, lang } = useLang();
  const theme = useTheme();
  const [assistOpen, setAssistOpen] = useState(false);
  // 后端 IPC 形状：ScriptConfig JSON（code + allowInsecure）
  const configJson = JSON.stringify({
    code: props.code,
    allowInsecure: props.allowInsecure,
  });

  const { validate, validating, validateOk, validateMsg, test, testing, testResult, fallbackToast } =
    useDraftProbe("script", configJson, props);

  return (
    <div className="qt-template-form">
      {props.allowInsecure && (
        <p className="qt-inline-warning">{t("edit.insecureWarn")}</p>
      )}
      <EditDialogSource
        Editor={ScriptEditor}
        kind="script"
        value={props.code}
        onChange={props.setCode}
        theme={theme}
        validate={validate}
        validating={validating}
      />

      <div className="qt-template-actions">
        <Button icon={Play} type="button" onClick={() => void test()} disabled={testing}>
          {testing ? t("edit.testing") : t("edit.test")}
        </Button>
        {!props.mobile && <Button type="button" aria-expanded={assistOpen} onClick={() => setAssistOpen((open) => !open)}>
          <span className="qt-ai-placeholder-icon" aria-hidden="true">AI</span>
          {t("edit.ai.open")}
        </Button>}
        <label className="qt-check-inline">
          <input
            type="checkbox"
            checked={props.allowInsecure}
            onChange={(e) => props.setAllowInsecure(e.target.checked)}
          />
          <span>{t("edit.allowInsecure")}</span>
        </label>
        {validateOk && !validateMsg && (
          <span className="qt-text-success">{t("edit.validated")}</span>
        )}
      </div>

      <small className="qt-field-hint">{t("edit.helpTip")}</small>
      {validateMsg && <p role="alert" className="qt-inline-error">{validateMsg}</p>}

      {testResult && (
        <div className="qt-template-result" role="status">
          {testResult.ok ? (
            <div>
              <p className="qt-text-success">{t("edit.testOk")}</p>
              {(testResult.data ?? []).map((d, i) => (
                <p key={i}>
                  {d.plan_name ? `${d.plan_name} · ` : ""}
                  {dataSummary(d, lang, props.primaryMetric)}
                </p>
              ))}
              {/* 回退警告（spec #137 T-23）：偏好与窗口数据形态不符时点名
                  窗口，右对齐不自动消失，供对照试查结果逐窗口看 */}
              {fallbackToast.node}
            </div>
          ) : (
            <p className={testResult.error?.kind === "transient" ? "qt-text-subdued" : "qt-text-danger"}>
              {testResult.error?.message}
            </p>
          )}
        </div>
      )}
      {!props.mobile && assistOpen && (
        <AiAssistPanel
          mode="script"
          providerName={props.providerName}
          baseUrl={props.baseUrl}
          draft={configJson}
          entryId={props.entryId}
          validationMessage={validateMsg}
          testError={testResult?.ok ? null : testResult?.error?.message}
          onClose={() => setAssistOpen(false)}
        />
      )}
    </div>
  );
}
