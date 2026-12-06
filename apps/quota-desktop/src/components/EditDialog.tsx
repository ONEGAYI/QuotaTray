// 添加/编辑对话框：native / template / script 三形态。
// 红线 3：key 框初始为空（占位符「已配置/未配置」），空 = 保持不变，永不回显明文。
// CodeMirror 编辑器经 theme prop 跟随主题三态解析结果（useTheme），
// 明暗两档由 @uiw/react-codemirror 内置主题提供。
import type { ReactCodeMirrorProps } from "@uiw/react-codemirror";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { lazy, Suspense, useMemo, useRef, useState } from "react";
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
import { NativeProviderPicker } from "./NativeProviderPicker";
import { AiAssistPanel } from "./AiAssistPanel";
import { PRESET_TEMPLATES, matchedPresetId, presetJsonOf, type PresetTemplate } from "./presetTemplates";
import { PricingSection } from "./PricingSection";
import { TemplateHelpCard } from "./TemplateHelpCard";
import { useMetricFallbackToast } from "./MetricFallbackToast";
import { isValidConsoleUrlInput } from "./providerCardView";
import { resolveSaveKeys } from "./editDialogView";
import { resolveGuideDoc } from "./guideIndex";
import { Button, DialogShell, SegmentedControl } from "./ui";

const GuideViewer = lazy(() => import("./GuideViewer").then((m) => ({ default: m.GuideViewer })));

// 普通账户和「运营商信息」页不需要编辑器；进入代码子页才并行加载编辑器与对应语法。
function lazyEditor(loadSyntax: () => Promise<NonNullable<ReactCodeMirrorProps["extensions"]>>) {
  return lazy(async () => {
    const [{ default: CodeMirror }, extensions] = await Promise.all([import("@uiw/react-codemirror"), loadSyntax()]);
    return {
      default: (props: Pick<ReactCodeMirrorProps, "value" | "onChange" | "theme">) => (
        <CodeMirror {...props} extensions={extensions} height="180px" basicSetup={{ foldGutter: false, autocompletion: false }} />
      ),
    };
  });
}
const JsonEditor = lazyEditor(() => import("@codemirror/lang-json").then(({ json }) => [json()]));
const ScriptEditor = lazyEditor(() => import("@codemirror/lang-javascript").then(({ javascript }) => [javascript()]));

interface Props {
  open: boolean;
  initial: ProviderEntry | null; // null = 新增
  usageCurrency?: string;
  mobile?: boolean;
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

export function EditDialog({ open, initial, usageCurrency, mobile = false, onClose }: Props) {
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
  const [templateSub, setTemplateSub] = useState<TemplateSub>("provider");
  // script 分支二级子页（语义同 template；默认先填运营商信息）
  const [scriptSub, setScriptSub] = useState<ScriptSub>("provider");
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
  const [guideOpen, setGuideOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // id 在打开期间保持稳定（新增时生成一次）
  const id = useMemo(() => initial?.id ?? newEntryId(), [initial]);
  const configured = Boolean(initial?.api_key_enc);
  const configured2 = Boolean(initial?.api_key2_enc);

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

  const save = useMutation({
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
        if (tab === "template") setTemplateSub("provider");
        if (tab === "script") setScriptSub("provider");
        throw new Error(t("edit.consoleUrlInvalid"));
      }
      let kind: ProviderKind;
      if (tab === "native") {
        if (!nativeProvider) throw new Error(t("edit.nativeRequired"));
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
        kind = { type: "template", ...(parsed as object) } as ProviderKind;
      }
      const entry: ProviderEntry = {
        id,
        name: trimmedName,
        kind,
        enabled: initial?.enabled ?? true,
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
        // 编辑无代理表单字段：保留卡片 Globe 开关的当前值
        //（缺失会被后端 serde 读成 false，静默重置用户开关）
        use_proxy: initial?.use_proxy,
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
    onError: (e) => setError(e.message),
  });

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
  const consoleUrlField = (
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
      <small>{t("edit.apiKeyHint")}</small>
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
    <label className="qt-field">
      <span>{t("edit.apiKey2")}</span>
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
    </label>
  );
  // CLI 凭据型 / 本机客户端型平台（订阅类）：凭据查询时读本机官方 CLI 或客户端，
  // 以提示卡替代 key 输入框（apiKey 恒空，保存走「空=保持」路径）；
  // 移动端元数据尚未就绪时同样阻止渲染普通密码框。
  const cliCredentialField = (
    <label className="qt-field">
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
    </label>
  );
  const antigravitySourceField = isAntigravity && !mobile && (
    <label className="qt-field">
      <span>{t("edit.antigravityQuotaSource")}</span>
      <select
        value={preferAntigravityCli ? "cli" : "desktop"}
        onChange={(event) => setPreferAntigravityCli(event.target.value === "cli")}
        className={`${inputCls} qt-select`}
      >
        <option value="desktop">{t("edit.antigravitySourceDesktop")}</option>
        <option value="cli">{t("edit.antigravitySourceCli")}</option>
      </select>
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
      <PricingSection
      key={`${tab}:${nativeProvider}`}
      preset={selectedPreset}
      customModels={selectedNativeMeta?.custom_models ?? []}
      initial={tab === initialTab ? initial?.pricing : undefined}
        onChange={(pricing) => {
          pricingRef.current = pricing;
        }}
      />
    </>
  );

  return (
    <DialogShell
      title={initial ? t("edit.titleEdit") : t("edit.titleAdd")}
      description={initial?.name ?? t("edit.descriptionAdd")}
      onClose={onClose}
      closeLabel={t("titlebar.close")}
      size="lg"
      className="qt-dialog-edit"
      footer={
        <>
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button
            variant="primary"
            type="submit"
            form="provider-edit-form"
            disabled={save.isPending || mobileCliUnsupported || mobileNativePolicyPending}
          >
            {save.isPending ? t("common.saving") : t("common.save")}
          </Button>
        </>
      }
    >
      <div className="qt-segmented qt-edit-tabs">
        {(["native", "template", "script"] as Tab[]).map((tabId) => (
          <button
            type="button"
            key={tabId}
            aria-pressed={tab === tabId}
            onClick={() => setTab(tabId)}
          >
            {tabId === "native"
              ? t("edit.tabNative")
              : tabId === "template"
                ? t("edit.tabTemplate")
                : t("edit.tabScript")}
          </button>
        ))}
      </div>

      <form
        id="provider-edit-form"
        className="qt-edit-form"
        onSubmit={(event) => {
          event.preventDefault();
          save.mutate();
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
              className={`qt-edit-subpage ${templateSub === "provider" ? "" : "qt-hidden"}`}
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
              className={`qt-edit-subpage ${scriptSub === "provider" ? "" : "qt-hidden"}`}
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
                  <NativeProviderPicker
                    metas={availableNativeMetas}
                    value={nativeProvider}
                    ariaLabel={t("edit.platform")}
                    placeholder={t("edit.platformPlaceholder")}
                    groupLabels={{
                      deepseek: "DeepSeek",
                      siliconflow: "SiliconFlow",
                      openrouter: "OpenRouter",
                      opencode: "OpenCode",
                      kimi: "Kimi",
                      zhipu: t("edit.platformGroupZhipu"),
                      zai: "Z.ai",
                      stepfun: "StepFun",
                      novita: "Novita AI",
                      minimax: "MiniMax",
                      aliyun: t("edit.platformGroupAliyun"),
                      claude: "Claude",
                      codex: "Codex",
                      gemini: "Gemini",
                      antigravity: "Antigravity",
                      grok: "Grok",
                    }}
                    onChange={setNativeProvider}
                  />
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
                    <select
                      value={planVariant}
                      onChange={(event) => setPlanVariant(event.target.value as PlanVariant)}
                      className={`${inputCls} qt-select`}
                    >
                      <option value="auto">{t("edit.planVariantAuto")}</option>
                      <option value="no_weekly">{t("edit.planVariantNoWeekly")}</option>
                      <option value="weekly">{t("edit.planVariantWeekly")}</option>
                    </select>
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

        {error && <p className="qt-inline-error">{error}</p>}
      </form>
      {guideOpen && guideDoc && (
        <Suspense fallback={null}>
          <GuideViewer lang={guideDoc.lang} docKey={guideDoc.key} onClose={() => setGuideOpen(false)} />
        </Suspense>
      )}
    </DialogShell>
  );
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
  const [validateMsg, setValidateMsg] = useState<string | null>(null);
  const [validateOk, setValidateOk] = useState(false);
  const [testResult, setTestResult] = useState<QueryOutcome | null>(null);
  const [testing, setTesting] = useState(false);
  const [assistOpen, setAssistOpen] = useState(false);
  // 回退提示（spec #137 T-23）：关闭态由共享 hook 门控，新试查重开
  const fallbackToast = useMetricFallbackToast(props.primaryMetric, testResult?.data ?? []);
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

  const validate = useMutation({
    mutationFn: () => api.validateTemplate(props.templateJson),
    onSuccess: () => {
      setValidateMsg(null);
      setValidateOk(true);
    },
    onError: (e) => {
      const dto = toTemplateError(e);
      setValidateOk(false);
      setValidateMsg(
        dto
          ? dto.field === "(json)"
            ? t("edit.jsonError", { msg: dto.reason })
            : t("edit.fieldError", { field: dto.field, reason: dto.reason })
          : String(e),
      );
    },
  });

  const test = async () => {
    setTesting(true);
    setTestResult(null);
    // 新一轮试查重新点亮回退提示（旧结论随旧数据一起作废）
    fallbackToast.reopen();
    try {
      const r = await api.testTemplate(
        props.templateJson,
        props.apiKey.trim() || null,
        props.baseUrl.trim() || null,
        props.apiKey2.trim() || null,
      );
      setTestResult(r);
    } catch (e) {
      setTestResult({
        ok: false,
        data: null,
        error: { kind: "deterministic", message: String(e) },
        at: null,
      });
    } finally {
      setTesting(false);
    }
  };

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
                // 内容已换，旧校验结论作废
                setValidateOk(false);
                setValidateMsg(null);
              }}
            >
              {t(presetLabels[preset.id])}
            </button>
          ))}
        </div>
        <small className="qt-field-hint">{t("edit.presetHint")}</small>
      </div>

      <label className="qt-field">
        <span className={labelCls}>{t("edit.templateJson")}</span>
        <div className="qt-code-editor">
          <Suspense fallback={null}>
            <JsonEditor
              value={props.templateJson}
              onChange={(v) => {
                props.setTemplateJson(v);
                setValidateOk(false);
                setValidateMsg(null);
              }}
              theme={theme}
            />
          </Suspense>
        </div>
      </label>

      <div className="qt-template-actions">
        <Button type="button" onClick={() => validate.mutate()} disabled={validate.isPending}>
          {t("edit.validate")}
        </Button>
        <Button type="button" onClick={() => void test()} disabled={testing}>
          {testing ? t("edit.testing") : t("edit.test")}
        </Button>
        {!props.mobile && <Button type="button" onClick={() => setAssistOpen((open) => !open)}>
          <span className="qt-ai-placeholder-icon" aria-hidden="true">AI</span>
          {t("edit.ai.open")}
        </Button>}
        {validateOk && !validateMsg && (
          <span className="qt-text-success">{t("edit.validated")}</span>
        )}
      </div>

      {validateMsg && <p className="qt-inline-error">{validateMsg}</p>}

      {testResult && (
        <div className="qt-template-result">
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
  const [validateMsg, setValidateMsg] = useState<string | null>(null);
  const [validateOk, setValidateOk] = useState(false);
  const [testResult, setTestResult] = useState<QueryOutcome | null>(null);
  const [testing, setTesting] = useState(false);
  const [assistOpen, setAssistOpen] = useState(false);
  // 回退提示（spec #137 T-23）：关闭态由共享 hook 门控，新试查重开
  const fallbackToast = useMetricFallbackToast(props.primaryMetric, testResult?.data ?? []);

  // 后端 IPC 形状：ScriptConfig JSON（code + allowInsecure）
  const configJson = JSON.stringify({
    code: props.code,
    allowInsecure: props.allowInsecure,
  });

  const validate = useMutation({
    mutationFn: () => api.validateScript(configJson),
    onSuccess: () => {
      setValidateMsg(null);
      setValidateOk(true);
    },
    onError: (e) => {
      const dto = toTemplateError(e);
      setValidateOk(false);
      setValidateMsg(
        dto
          ? dto.field === "(json)"
            ? t("edit.jsonError", { msg: dto.reason })
            : t("edit.fieldError", { field: dto.field, reason: dto.reason })
          : String(e),
      );
    },
  });

  const test = async () => {
    setTesting(true);
    setTestResult(null);
    // 新一轮试查重新点亮回退提示（旧结论随旧数据一起作废）
    fallbackToast.reopen();
    try {
      const r = await api.testScript(
        configJson,
        props.apiKey.trim() || null,
        props.baseUrl.trim() || null,
        props.apiKey2.trim() || null,
      );
      setTestResult(r);
    } catch (e) {
      setTestResult({
        ok: false,
        data: null,
        error: { kind: "deterministic", message: String(e) },
        at: null,
      });
    } finally {
      setTesting(false);
    }
  };

  return (
    <div className="qt-template-form">
      {props.allowInsecure && (
        <p className="qt-inline-warning">{t("edit.insecureWarn")}</p>
      )}
      <label className="qt-field">
        <span className={labelCls}>{t("edit.scriptCode")}</span>
        <div className="qt-code-editor">
          <Suspense fallback={null}>
            <ScriptEditor
              value={props.code}
              onChange={(v) => {
                props.setCode(v);
                setValidateOk(false);
                setValidateMsg(null);
              }}
              theme={theme}
            />
          </Suspense>
        </div>
      </label>

      <div className="qt-template-actions">
        <Button type="button" onClick={() => validate.mutate()} disabled={validate.isPending}>
          {t("edit.validate")}
        </Button>
        <Button type="button" onClick={() => void test()} disabled={testing}>
          {testing ? t("edit.testing") : t("edit.test")}
        </Button>
        {!props.mobile && <Button type="button" onClick={() => setAssistOpen((open) => !open)}>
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

      {validateMsg && <p className="qt-inline-error">{validateMsg}</p>}

      {testResult && (
        <div className="qt-template-result">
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
