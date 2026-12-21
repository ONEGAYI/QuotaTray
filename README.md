# QuotaTray

<p align="center">
  <strong>中文</strong> | <a href="README.en.md">English</a>
</p>

<p align="center">
  <img src="assets/pics/hero-banner-zh.png" alt="QuotaTray：多平台 AI 余额，托盘一眼看清" width="100%">
</p>

<p align="center">
  <strong>不用再挨个登录控制台查余额——常驻系统托盘，一眼看清全部 AI 平台的余量、峰谷价与消耗走势。</strong>
</p>

<p align="center">
  <a href="https://github.com/ONEGAYI/QuotaTray/releases"><img src="https://img.shields.io/badge/OS-Windows%20%7C%20Android%20Preview-5b5ce2" alt="OS"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-14835f" alt="License"></a>
  <a href="#安装与下载"><img src="https://img.shields.io/badge/纯托盘常驻-~4%20MB%20%7C%200%20WebView2-3d78dd" alt="Footprint"></a>
</p>

<p align="center">
  <a href="#眼见为实">界面实拍</a> ·
  <a href="#核心体验">核心体验</a> ·
  <a href="#安装与下载">安装与下载</a> ·
  <a href="#进阶与技术细节">平台列表 / CLI / 模板脚本</a> ·
  <a href="#使用边界与文档">边界与文档</a>
</p>

如果你同时在 DeepSeek、OpenRouter、Kimi、智谱、Claude、Codex、Antigravity 等多家平台消费或订阅 AI，余额与配额散落在各自的网页控制台里，每次排查都要切标签页、重新登录。QuotaTray 把这件事压缩成托盘上的一眼：开箱支持 **17 个主流平台**，其余小众站用模板或 AI 辅助几分钟接入，所有凭据全程密文存储、永不落明文。

---

## 眼见为实

| 以前怎么折腾 | 装上 QuotaTray 之后 | 你只需做什么 |
| --- | --- | --- |
| 切 4–5 个浏览器标签页登录各家后台，才发现某张 Key 快欠费 | 托盘细圆环直接显示核心余量，低于阈值变色告警、恢复自动通知 | 瞟一眼任务栏，鼠标悬停扫览全账户 |
| 常驻桌面工具动辄吃掉 200+ MB 浏览器进程内存 | 关闭窗口或闲置 5 分钟后自动销毁 WebView2，**仅留约 4 MB 原生进程后台轮询** | 放心开机自启，几乎无感常驻 |
| 明文存 Key 的第三方工具让人不敢同步配置、不敢给别人看屏幕 | 主密钥交由系统凭据库托管，界面永不回显明文，密码档迁移包可安全存网盘 | 填一次 Key 或免 Key 直读本机 CLI |
| 搞不清现在是不是空闲半价时段、这一周到底烧了多少额度 | 实时显示峰谷三价与下次切换时间，双定位线直接算出区间净消耗与速率 | 点开统计图，拉两条定位线即得结论 |

<p align="center">
  <img src="assets/pics/主题切换动效.webp" alt="明暗主题三态切换圆形扩散动效" width="760"><br>
  <sub>浅色 / 深色 / 跟随系统三态切换，圆形扩散过渡动效</sub>
</p>

<table>
  <tr>
    <td align="center" width="38%">
      <img src="assets/pics/托盘悬停浮窗.png" alt="托盘悬停面板单账户视图" width="320"><br>
      <sub>托盘悬停面板（单账户视图示例；现已支持「全部账户列表 + 详情抽屉」双模式）</sub>
    </td>
    <td align="center" width="62%">
      <img src="assets/pics/使用统计多曲线比较.png" alt="使用统计多曲线趋势比较" width="560"><br>
      <sub>使用统计：最多 4 条曲线同屏对比，支持近 24 小时 / 7 天视图与双定位线测量</sub>
    </td>
  </tr>
</table>

---

## 核心体验

### 1. 常驻托盘却几乎不占内存，状态一眼掌握

还在担心为了看个余额多常驻一个吃内存的“浏览器壳子”？

- **纯托盘 0 个 WebView2 进程**：开机自启、关闭主窗口，或悬停面板连续隐藏满 5 分钟后，渲染进程彻底释放归零，仅保留约 **4 MB** 的纯原生 Rust 宿主在后台静默轮询、跟随系统深浅主题换色并接管消息中心。
- **全账户悬停抽屉 + 自由选窗**：托盘细圆环清晰呈现大号数字与告警色；悬停默认一屏列出全部启用账户，点击滑出详情抽屉，还能直接点选任意多窗口条目的默认托盘显示窗口。
- **低额告警与额度恢复双提醒**：展示与提醒全面采用直观的**剩余百分比**——余量跌破阈值及时提醒，订阅额度回满（默认 95% 可调）自动推送恢复通知；冷启动配有同源明暗闪光骨架屏，并自动记住你的窗口位置与上次页签。

### 2. 17 个主流平台开箱即用，小众站靠模板和 AI 搞定

每换一个中转站或新厂商就要等作者发新版适配？不需要。

- **按量 API + 订阅免 Key 全覆盖**：内置 DeepSeek、SiliconFlow、OpenRouter、Kimi / Kimi Code、智谱 / Z.ai、StepFun、Novita、MiniMax、OpenCode Go、阿里云余额，以及 **免填 API Key** 直接只读本机已登录官方 CLI 的 Claude、Codex、Gemini Code Assist、Antigravity 与 Grok 订阅（游戏反作弊短时拦截凭据文件时自动走进程内快照不断流）。
- **声明式模板 + QuickJS 脚本 + AI 辅助**：未预置的站点只需一段 JSON 模板或受限沙箱脚本即可接入；内置 NewAPI、米醋 API 等开箱预设，更提供「AI 辅助 / 本机 Agent」一键提示词，生成结果可直接整体粘贴试查。
- **个性整理，一眼区分多账号**：支持为每个条目自定义头像（内置品牌图或上传自有 PNG / SVG），并支持卡片一键直达对应平台控制台与内置配置指引。

### 3. 峰谷三价与消耗走势，每一分钱花得明白

调 API 总是凭感觉烧钱，或者忘了等空闲时段再跑批量任务？

- **实时峰谷时段与三价速查**：按「周几 + 时间段」展示高峰/空闲状态、下次翻转时间以及缓存命中 / 未命中 / 输出三档价格；价格目录随仓库数据文件每 6 小时自动更新，官方调价无需等待应用发版。
- **多曲线对比 + 双定位线测量**：最多 4 条「平台 + 窗口」曲线同屏对比，支持近 24 小时与 7 天视图；放上两条竖直定位线即可直接读取区间时间差、净消耗、累计消耗/恢复分解与平均消耗速率（`%/h` 或 `单位/h`）。
- **弱网自愈不留空白**：网络抖动或代理切节点时自动重试，短时失败保留上次有效快照不白屏；常驻滚动日志让排障有迹可循。

### 4. 凭据全程密文，换电脑迁移也能放心存网盘

市面上不少工具要求把 API Key 明文写进 JSON，备份或同步网盘总提心吊胆。

- **只读余额、不改写外部配置**：QuotaTray 不写入任何 CLI 工具配置文件，因此能够把凭据从头到尾锁在 AES-256-GCM 密文中，机器主密钥由操作系统凭据库托管且永不导出，前端界面全程不接触明文。
- **双档双模跨机迁移**：导出默认推荐**密码档**（口令经 Argon2id 派生加密，密钥不随包写入，可安全存入网盘长期备份）；导入默认**合并模式**，只补缺条目与历史，不丢本机任何数据。
- **同一核心，GUI 与 CLI 平级共享**：偏好终端或自动化脚本的用户可以直接使用 `quota` 命令行，支持全命令 `--json`、轮询监控、定价目录管理与配置迁移，与桌面端共用同一份加密配置与历史库。

---

## 安装与下载

### Windows x64（推荐，3 步上手）

1. 前往 [GitHub Releases](https://github.com/ONEGAYI/QuotaTray/releases) 下载最新安装包 `QuotaTray_<版本>_x64-setup.exe` 并完成安装。
2. 启动后点击右上角添加账户：按量平台填入 API Key，订阅平台（Claude / Codex / Gemini / Antigravity / Grok）直接选用，自动读取本机已登录的官方 CLI。
3. 关闭主窗口即可最小化为纯托盘常驻；在「设置」中可按需开启开机自启、网络代理与低额/恢复提醒。

| 运行前提 | 要求说明 |
| --- | --- |
| 桌面操作系统 | Windows 10 / 11（需系统内置 WebView2 Runtime，现代 Win10/11 已自带） |
| 命令行 `quota.exe` | 随便携包或源码构建提供，无图形依赖，可直接在终端或 CI 脚本中运行 |
| 移动端 | Android 7.0+（ARM64，当前为 Preview 阶段） |

### 便携版（Windows x64 / ARM64 预览版）

Windows x64 下载 `*-x64-portable.zip`；ARM64（预览版）下载 `*-arm64-preview-portable.zip`。解压到任意可写目录运行，数据全部保留在程序旁的 `Data/` 目录，删除整个目录即卸载；首次运行会弹出安全确认。包内同时包含桌面端（`QuotaTray.exe`）与命令行（`quota.exe`），共用同一份 `Data/` 数据。

> ⚠️ **便携版安全提示**：便携版会将用于解密凭据的主密钥保存在 `Data/portable.key`。虽然配置中的凭据仍以 AES-GCM 密文存储，但密钥与密文位于同一便携目录，因此整个 `Data/` 目录的保密级别等同明文凭据。请勿将其上传网盘、提交版本库或交给他人；若存储介质遗失或目录泄露，请立即轮换其中使用的全部 API Key。

### Windows on ARM

- **ARM64（预览版）**：下载 `*-arm64-preview.zip`，解压后运行 `QuotaTray.exe`。该包不带安装器，配置与主密钥沿用安装态目录与系统凭据库。
- **ARM64（预览版）便携版**：下载 `*-arm64-preview-portable.zip`，数据与便携主密钥均位于程序旁的 `Data/`。

> 🧪 **ARM64 预览版**：ARM64 构建已通过交叉编译与产物架构检查，但尚未完成真实 Windows on ARM 设备的完整运行验收。该资产仅供预览和反馈，不应视为稳定支持。

### Android（预览版）

从 [Releases](https://github.com/ONEGAYI/QuotaTray/releases) 下载由 CI 固定密钥签名的 APK（`QuotaTray_<版本>_android-arm64.apk`，同签名可覆盖升级）。Android 端复用同一 Rust 核心、配置格式与 Android Keystore 主密钥保护，采用触摸优先底部导航与全屏表单，已接入消息中心、系统通知、可选后台周期刷新（默认关闭）以及应用内 APK 下载安装链；依赖桌面 CLI 的订阅平台暂不支持。详见 [Android 端预览版说明](docs/Android端预览版说明.md)。

> 🧪 **Android 预览版**：Android 端已在模拟器完成冒烟验收，但尚未完成真实设备的完整运行验收。该资产仅供预览和反馈，不应视为稳定支持。

---

## 进阶与技术细节

以下内容收纳完整平台表、自定义查询语法、CLI 命令参考、安全设计细则及源码开发指南，按需展开查阅。

<details>
<summary><strong>完整预置平台一览（17 个平台 / 23 个站点注册项）</strong></summary>

| 平台 | 站点 | 凭据与说明 |
| --- | --- | --- |
| DeepSeek | — | 单站双币，余额接口自动返回币种；内置峰谷定价目录 |
| SiliconFlow | 国内站 / 国际站 | CNY / USD（注：国内站 `/v1/user/info` 官方已停服，国际站正常） |
| OpenRouter | — | `remaining = credits − usage` |
| Kimi Open Platform | 国内站 / 国际站 | 余额 + 代金券 / 现金拆分展示 |
| Kimi Code | kimi.com/code / kimi.ai/code | 5 小时 + 周额度窗口与重置倒计时 |
| 智谱 / Z.ai 通用 API | 国内站 / 国际站 | 按量计费余额，Bearer API Key；内置定价目录 |
| 智谱 / Z.ai Coding Plan | 国内站 / 国际站 | 套餐多窗口用量（支持变体选择），裸 Key |
| StepFun | — | 顶层 balance，CNY |
| Novita AI | — | `availableBalance ÷ 10000 = USD` |
| MiniMax Coding Plan | 国内站 / 国际站 | 5 小时 + 周额度窗口 |
| OpenCode Go | — | Go / Go Plus 订阅的 5 小时 / 周 / 月三窗口，Bearer `oc_sk_` Key（非公开文档接口） |
| 阿里云余额 | — | 账户级可用额度（百炼按量扣费来源），AccessKey ID + Secret 双凭据，应用内含 RAM 最小权限指引 |
| Claude 订阅 | — | Pro / Max 多窗口用量，**免 Key**，只读本机 Claude Code 登录 |
| Codex（ChatGPT 订阅） | — | Plus / Pro 双窗口用量，**免 Key**，只读本机 Codex CLI 登录 |
| Gemini Code Assist | — | 按模型组剩余配额，**免 Key**，只读本机 Gemini CLI 登录 |
| Antigravity | — | Gemini / Claude / GPT 多模型池 5 小时与周限额，**免 Key**，支持优先官方 CLI 或本机客户端回退 |
| Grok 订阅 | — | SuperGrok credits 用量，**免 Key**，只读本机 Grok CLI 登录 |

> 订阅型与本机客户端平台（Claude / Codex / Gemini / Antigravity / Grok）无需填写 API Key，查询时仅只读本机凭据或调用本机只读查询，绝不写回或导出。智谱 / Z.ai、OpenCode Go 及部分订阅端点采用社区广泛使用的稳定接口；全部自动化测试均使用 mock，不依赖真实账号。

</details>

<a id="自定义查询声明式模板"></a>
<details>
<summary><strong>自定义查询：声明式模板（零代码 JSON 接入）</strong></summary>

多数平台的余额接口是「一个 GET + 鉴权头 + 取字段 ± 算术」，写一段 JSON 即可接入：

```json
{
  "request": {
    "url": "{{baseUrl}}/v1/user/info",
    "headers": { "Authorization": "Bearer {{apiKey}}" }
  },
  "extract": {
    "remaining": "$.data.totalBalance",
    "unit": { "const": "CNY" }
  },
  "transforms": [
    { "op": "multiply", "field": "remaining", "by": 0.01 }
  ],
  "windows": []
}
```

- `extract` 支持 JSONPath 子集（`$.a.b[0]`）取值或常量定义，`transforms` 提供受限算术（乘 / 除 / 加 / 减 / 取整），全程无 eval。
- `windows` 支持展开同构多窗口数组；保存时静态校验，URL 默认仅允许 HTTPS 且须与 `{{baseUrl}}` 同源（loopback 除外）。
- 桌面端内置 NewAPI、米醋 API 等开箱预设；更多可运行示例见 [examples/templates/](examples/templates/)，可用 `quota template test` 试查验证。

</details>

<a id="自定义查询js-脚本"></a>
<details>
<summary><strong>自定义查询：JS 脚本（QuickJS 沙箱兜底）</strong></summary>

遇到跨字段运算、循环聚合或响应重组等模板覆盖不了的接口，可用 QuickJS 沙箱脚本走 `{request, extract}` 两阶段协议，网络请求由宿主代发：

```js
function request() {
  // {{apiKey}} / {{baseUrl}} 为宿主注入占位，脚本本身不含密钥，可安全分享
  return { url: "{{baseUrl}}/v1/quota", headers: { "Authorization": "Bearer {{apiKey}}" } };
}
function extract(resp) {
  // resp 为已解析的 JSON 响应，返回单对象或多窗口数组
  return [{ plan_name: "week", used: resp.week.used, unit: "%", reset_at: Date.parse(resp.week.reset) }];
}
```

- 沙箱严格限制 **16 MiB 内存**、单次 **5 秒 CPU** 上限，无网络与文件系统访问；错误响应中的回显密钥自动先脱敏后截断。
- 可运行示例见 [examples/scripts/](examples/scripts/)，支持 `quota script test` 试查与 `quota assist` 离线模拟调试。

</details>

<details>
<summary><strong>命令行工具（quota-cli 速查）</strong></summary>

`quota` 与 GUI 共享同一 Rust 核心、加密配置与 SQLite 历史库，全命令支持 `--json` 输出与中英双语（`--lang zh|en|system`），退出码三分（`0` 全部成功 / `1` 存在确定性失败 / `2` 仅瞬时失败）：

```text
quota natives                       # 列出全部预置平台
quota add                           # 交互式添加供应商（掩码输入 Key）
quota query                         # 并行查询全部启用条目
quota query --watch --interval 5    # 轮询模式（同步落盘滚动日志）
quota history <id>                  # 查看条目余额/额度历史趋势
quota pricing show <id>             # 查看生效峰谷定价与当前时段判定
quota pricing catalog status|update # 查看或手动拉取定价目录更新
quota template test --json          # 模板静态校验 + 真实试查
quota script test --json            # 脚本沙箱校验 + 真实试查
quota assist schema|validate|simulate|test  # 供外部 AI Agent 离线校验与安全试查
quota config export <路径>          # 导出迁移包（交互选密码档或便捷档）
quota config import <路径> [--strategy merge|overwrite]  # 导入配置（默认合并）
quota clear --yes                   # 清空全部用户数据（非交互必须 --yes）
quota update --check                # 检测新版本
quota update login|logout           # GitHub OAuth 登录/退出，提升更新检测配额
```

</details>

<details>
<summary><strong>安全架构与三种数据形态对照</strong></summary>

安装版密钥分层如下：

```text
系统凭据库（Windows 凭据管理器 / Android Keystore）
  └─ 主密钥：32 字节纯随机，首次运行生成，永不导出、不落明文
        │ AES-256-GCM
        ▼
~/.quotatray/config.json 中的凭据字段（v1:<base64>，带版本号与认证标签）
```

- 主密钥每机独立、源码零硬编码；日志与错误文案中的密钥一律先脱敏后截断（`sk-****<尾4位>`）；WebView 前端全程不接触明文凭据，编辑凭据走只写通道不回显。
- GitHub 更新登录令牌同样经 Vault AES-256-GCM 独立加密存盘（`github_auth.json`），不写入迁移包。

| 数据形态 | 主密钥位置 | 保密级别 | 处置建议 |
| --- | --- | --- | --- |
| 安装版（默认） | 系统凭据库，不落盘 | 配置文件离开本机不可解 | 可正常本机备份 |
| 便携版 | `Data/portable.key`，与密文同目录 | 整个 `Data/` 等同明文凭据 | 勿上传网盘 / 入库 / 外传；泄露即轮换全部 Key |
| 迁移包 · 密码档（v3，默认推荐） | 由用户口令经 Argon2id 实时派生，不随包 | 依赖口令强度，可安全外存 | 妥善保管口令，可放心存网盘 |
| 迁移包 · 便捷档 | 每次导出新生成 32 字节一次性密钥，随包携带 | 等同明文凭据 | 迁移完成后立即删除 |

- 「清空全部数据」（设置 → 数据管理 或 `quota clear`）会清除供应商条目、凭据密文、GitHub 登录态、定价配置与历史记录，保留主密钥与应用偏好，不构成文件系统级安全擦除承诺。

</details>

<details>
<summary><strong>更新检测、从源码构建与开发目录清理</strong></summary>

**更新检测与限流保护**

- 定期或手动检查 GitHub Releases，自动按直连优先、失败经代理兜底的双通道请求，并持久化 ETag 缓存（`304 Not Modified` 不消耗限额）。
- 若处于 TUN 或共享代理出口遭遇匿名 60 次/小时限流，可在「设置 · 更新」或执行 `quota update login` 登录 GitHub（OAuth Device Flow，仅公开只读权限），立即将限额提升至 **5,000 次/小时**。
- 如果 GitHub 返回了刷新令牌，QuotaTray 会加密保存，并在检查更新时自动续期。旧版授权若已失效，请在新版重新登录一次。网络暂时不可用时会保留授权，留待下次检查重试。

**从源码构建**（要求 Rust ≥ 1.88、Node.js、pnpm）：

```powershell
# 1. 构建桌面端安装包
cd apps/quota-desktop
pnpm install
pnpm tauri build

# 2. 仓库根目录一键组装 Windows x64 安装包 + 便携包
cd ../..
.\package

# 3. Windows on ARM 预览包（需 ARM64 MSVC + clang 工具链）
.\package -Arch arm64

# 4. 仅构建命令行工具
cargo build -p quota-cli --release
```

**清理开发目录**（仓库根目录运行，仅操作白名单构建产物）：

```powershell
.\clean 1              # 轻量：增量与 Vite 缓存
.\clean 2              # 标准：额外清理 target/debug，保留 release
.\clean 3              # 深度：清理完整 target 与 node_modules
.\clean 3 -WhatIf      # 仅预览清理目标，不删除
```

</details>

---

## 使用边界与文档

- **同机安全边界**：系统凭据库防护水位与浏览器保存密码一致；同机同用户恶意软件或内存读取超出桌面工具防线。
- **SiliconFlow 国内站接口现状**：官方国内站 `/v1/user/info` 已停止服务（HTTP 410），客户端会明确提示“接口停服而非 Key 无效”，国际站不受影响。
- **Antigravity 授权提示**：官方 CLI 方式依赖账号对应套餐的授权支持；若采用本地桌面客户端调试端口回退（`--remote-debugging-port=0`），端口开启期间本机同用户进程可访问该调试端口，停用后建议移除参数并重启，详见 [Antigravity 配置指引](docs/guide/zh/antigravity-setup-guide.md)。
- **预览版范围**：Windows on ARM 与 Android 端尚未完成完整物理真机矩阵验收，目前均按 Preview 提供反馈与试用。

### 路线图

- [x] 纯托盘 0 WebView2 进程常驻与按需生命周期
- [x] QuickJS 沙箱脚本查询、AI 辅助调试与双档双模加密迁移
- [x] 模型与定价目录独立自动更新、双定位线消耗分析与 GitHub OAuth 更新提额
- [ ] 更多预置平台适配
- [ ] 桌面端更新一键自动安装体验增强
- [ ] Windows on ARM 与 Android 真机完整矩阵验收

### 文档直达

| 想了解什么 | 文档入口 |
| --- | --- |
| 完整版本变更记录 | [CHANGELOG.md](CHANGELOG.md) |
| Android 预览版实现、安全边界与构建 | [docs/Android端预览版说明.md](docs/Android端预览版说明.md) |
| 阿里云余额 RAM 最小权限配置指引 | [docs/guide/zh/aliyun-balance-setup-guide.md](docs/guide/zh/aliyun-balance-setup-guide.md) |
| Antigravity 配置指引 | [docs/guide/zh/antigravity-setup-guide.md](docs/guide/zh/antigravity-setup-guide.md) |
| 模型与定价目录维护指南 | [docs/定价目录维护指南.md](docs/定价目录维护指南.md) |
| 声明式模板与 JS 脚本示例 | [examples/templates/](examples/templates/) · [examples/scripts/](examples/scripts/) |

## 致谢与许可证

余额查询的统一结果模型与错误双轨分类参考了 [cc-switch](https://github.com/farion1231/cc-switch)（MIT 许可）的实践，感谢其开源贡献。

本项目基于 [MIT](LICENSE) 许可证开源 © 2026 ONEGAYI。
