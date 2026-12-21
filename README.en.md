# QuotaTray

<p align="center">
  <a href="README.md">中文</a> | <strong>English</strong>
</p>

<p align="center">
  <img src="assets/pics/hero-banner-en.png" alt="QuotaTray: All AI Quotas, One Glance in Your Tray" width="100%">
</p>

<p align="center">
  <strong>Stop juggling web consoles just to check your balances — stay in the system tray and see every AI quota, off-peak price, and usage trend at a glance.</strong>
</p>

<p align="center">
  <a href="https://github.com/ONEGAYI/QuotaTray/releases"><img src="https://img.shields.io/badge/OS-Windows%20%7C%20Android%20Preview-5b5ce2" alt="OS"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-14835f" alt="License"></a>
  <a href="#install--download"><img src="https://img.shields.io/badge/Idle%20Tray-~4%20MB%20%7C%200%20WebView2-3d78dd" alt="Footprint"></a>
</p>

<p align="center">
  <a href="#see-it-in-action">Screenshots</a> ·
  <a href="#what-you-get">Highlights</a> ·
  <a href="#install--download">Install</a> ·
  <a href="#advanced--technical-reference">Platforms / CLI / Templates</a> ·
  <a href="#boundaries--docs">Boundaries & Docs</a>
</p>

If you split AI spending or subscriptions across DeepSeek, OpenRouter, Kimi, Z.ai, Claude, Codex, Antigravity, and other providers, checking remaining quota means bouncing through half a dozen logins. QuotaTray brings them all into one tray icon: **17 built-in platforms** out of the box, JSON templates & JS scripts for everything else, and end-to-end encrypted credentials that never sit on disk in plaintext.

---

## See It in Action

| Before QuotaTray | With QuotaTray | All You Have to Do |
| --- | --- | --- |
| Open 4–5 dashboards and log in again just to spot a low balance | A crisp tray ring shows your key quota live, warns when low, and notifies on recovery | Glance at the taskbar or hover to scan all accounts |
| Tray apps quietly burn 200+ MB in background browser processes | Closing windows or idling 5 min destroys WebView2 — **~4 MB native Rust host left running** | Leave autostart on without feeling it |
| Plaintext API keys make cloud backups and screen sharing risky | Master key stays in the OS vault, UI never echoes secrets, password-protected exports are cloud-safe | Enter keys once, or reuse local CLI logins with zero keys |
| Guess whether off-peak pricing is active or how fast quota is burning | Live peak/off-peak pricing & flip countdown, plus dual chart markers for net usage and burn rate | Drop two markers on the chart to measure any span |

<p align="center">
  <img src="assets/pics/主题切换动效.webp" alt="Theme switch circular reveal animation" width="760"><br>
  <sub>Light / dark / system tri-state theme switching with a circular reveal transition</sub>
</p>

<table>
  <tr>
    <td align="center" width="38%">
      <img src="assets/pics/托盘悬停浮窗.png" alt="Tray hover panel single-account view" width="320"><br>
      <sub>Tray hover panel (single-account view shown; now also supports the default All Accounts list + detail drawer)</sub>
    </td>
    <td align="center" width="62%">
      <img src="assets/pics/使用统计多曲线比较.png" alt="Usage stats multi-curve comparison" width="560"><br>
      <sub>Usage stats: compare up to 4 curves across 24h / 7d windows with dual measurement markers</sub>
    </td>
  </tr>
</table>

---

## What You Get

### 1. Always in the Tray, Practically Zero Memory Footprint

Tired of desktop utilities spawning heavy background browser processes just to show a tiny status icon?

- **0 WebView2 processes when idle**: On autostart, after closing the main window, or after the hover panel stays hidden for 5 minutes, all WebView2 processes exit completely — leaving a **~4 MB** native Rust host handling background polling, system theme tracking, and your message center.
- **All-account hover drawer + click-to-pin tray window**: High-DPI tray rings render sharp numbers and alert colors; hovering shows every enabled account at once, slides out a detail drawer on click, and lets you pick which quota window drives the tray icon.
- **Low-quota & recovery notifications**: Displays and alerts use intuitive **remaining percentage** across the board — get notified when quota drops below your threshold and again once it recovers (default 95%, customizable). Cold opens use a theme-matched shimmer skeleton and restore your exact window geometry and last tab.

### 2. 17 Built-in Platforms + Templates, Scripts & AI Assist

No waiting for an app release every time you add a new relay or niche provider.

- **Pay-as-you-go APIs + key-free local subscriptions**: Supports DeepSeek, SiliconFlow, OpenRouter, Kimi / Kimi Code, Zhipu / Z.ai, StepFun, Novita, MiniMax, OpenCode Go, Alibaba Cloud balance, plus **no-API-key** read-only queries for Claude, Codex, Gemini Code Assist, Antigravity, and Grok via your locally signed-in official CLI (with in-memory credential fallback so anti-cheat file locks don't interrupt refreshes).
- **Declarative JSON templates, QuickJS scripts & AI Assist**: Wire up custom endpoints with zero code via JSON templates, or drop into a sandboxed JS script for complex responses. Ships with ready-to-use presets (NewAPI, MicuAPI, etc.) and one-click AI Assist prompts whose output pastes straight into the editor.
- **Personalize your cards**: Set custom avatars per entry (built-in brand icons or your own PNG / SVG), jump straight to each provider's billing console, and read built-in bilingual setup guides in-app.

### 3. Off-Peak Pricing & Usage Analytics That Make Sense

Know what you pay right now and how quickly your limits move.

- **Live peak / off-peak pricing**: Track peak vs. off-peak windows by weekday and hour with cache-hit / cache-miss / output rates per million tokens. The official pricing catalog checks for data-only updates every 6 hours — price changes land without upgrading the app.
- **Multi-curve charts + dual markers**: Compare up to 4 provider + window series over 24h or 7d views. Place two vertical markers to read elapsed time, net usage, observed burn vs. recovery breakdown, and average burn rate (`%/h` or `unit/h`).
- **Resilient on flaky networks**: Transient network/proxy blips auto-retry, last-good snapshots keep your cards populated without blanking out, and rolling JSONL logs make troubleshooting straightforward.

### 4. Encrypted End to End — Even Your Cloud Backups

QuotaTray only *reads* balances and never writes into any CLI tool's config files — which is why credentials stay encrypted at every step.

- **OS-backed encryption**: API keys are stored as AES-256-GCM ciphertext; the per-machine master key lives in the OS credential vault and is never exported. The UI never receives plaintext keys.
- **Dual-tier, dual-mode migration**: Export defaults to a **password-protected tier** (Argon2id-derived key, never embedded in the file — safe for cloud storage); import defaults to **merge mode** so you add missing entries and history without wiping local data.
- **First-class CLI (`quota`)**: Scriptable terminal companion sharing the exact same Rust core, encrypted config, and SQLite history — with `--json` on every command, `--watch` polling, pricing catalog updates, and migration commands.

---

## Install & Download

### Windows x64 (Recommended — 3 Steps)

1. Download `QuotaTray_<version>_x64-setup.exe` from [GitHub Releases](https://github.com/ONEGAYI/QuotaTray/releases) and run the installer.
2. Add your accounts: paste an API key for pay-as-you-go providers, or pick a local subscription provider (Claude / Codex / Gemini / Antigravity / Grok) to read from your existing CLI login automatically.
3. Close the window to keep QuotaTray running silently in your tray; optionally enable autostart, proxy settings, and quota alerts in **Settings**.

| Requirement | Details |
| --- | --- |
| Desktop OS | Windows 10 / 11 (requires WebView2 Runtime, built into modern Windows 10/11) |
| CLI (`quota.exe`) | Included in portable zips or built from source; no GUI dependencies |
| Mobile | Android 7.0+ (ARM64, currently Preview) |

### Portable (Windows x64 / ARM64 Preview)

For Windows x64, download `*-x64-portable.zip`; for ARM64 (Preview), download `*-arm64-preview-portable.zip`. Extract to any writable folder and run — all data stays in the adjacent `Data/` folder, and deleting the folder uninstalls. First run shows a security confirmation. Both GUI (`QuotaTray.exe`) and CLI (`quota.exe`) are bundled and share the same `Data/` folder.

> ⚠️ **Portable security notice**: the portable build stores the master key that decrypts your credentials in `Data/portable.key`. Although credentials remain AES-GCM encrypted in the configuration, the key and the ciphertext live in the same portable directory, so the entire `Data/` folder must be treated as plaintext credentials. Do not upload it to cloud drives, commit it to version control, or share it with others; if the medium is lost or the folder leaks, rotate every API key it contained immediately.

### Windows on ARM

- **ARM64 (Preview)**: Download `*-arm64-preview.zip`, extract, and run `QuotaTray.exe`. No installer; uses the standard installed-mode data directory and OS credential store.
- **ARM64 (Preview), portable**: Download `*-arm64-preview-portable.zip`; all data and the portable master key live in the adjacent `Data/` folder.

> 🧪 **ARM64 Preview**: The ARM64 build has passed cross-compilation and artifact architecture checks, but has not completed full runtime validation on a physical Windows on ARM device. It is provided for preview and feedback only and must not be treated as stable support.

### Android (Preview)

Download the CI-signed APK (`QuotaTray_<version>_android-arm64.apk`, ARM64) from [Releases](https://github.com/ONEGAYI/QuotaTray/releases); same-signature builds upgrade in place. Android shares the same Rust core, config format, and Android Keystore protection with a touch-first layout, message center, system notifications, optional background periodic refresh (off by default), and in-app APK download/install flow. Desktop-CLI subscription providers are not supported on Android. See the Chinese [Android Preview notes](docs/Android端预览版说明.md).

> 🧪 **Android Preview**: the Android build has passed emulator smoke acceptance but has not completed full acceptance on physical devices. Treat the asset as preview-only, not stable support.

---

## Advanced & Technical Reference

Expand any section below for the complete platform matrix, template/script syntax, CLI commands, security architecture, or source build steps.

<details>
<summary><strong>Built-in Platforms (17 Platforms / 23 Site Entries)</strong></summary>

| Platform | Site | Credentials & Notes |
| --- | --- | --- |
| DeepSeek | — | Single site, dual currency from API; built-in off-peak pricing catalog |
| SiliconFlow | CN / Global | CNY / USD (note: CN `/v1/user/info` was discontinued upstream; Global works normally) |
| OpenRouter | — | `remaining = credits − usage` |
| Kimi Open Platform | CN / Global | Balance with voucher / cash breakdown |
| Kimi Code | kimi.com/code / kimi.ai/code | 5-hour + weekly windows with reset countdown |
| Zhipu / Z.ai General API | CN / Global | Pay-as-you-go balance, Bearer API key; built-in pricing catalog |
| Zhipu / Z.ai Coding Plan | CN / Global | Multi-window plan usage (supports plan variants), raw key |
| StepFun | — | Top-level balance, CNY |
| Novita AI | — | `availableBalance ÷ 10000 = USD` |
| MiniMax Coding Plan | CN / Global | 5-hour + weekly quota windows |
| OpenCode Go | — | Go / Go Plus 5h / weekly / monthly windows, Bearer `oc_sk_` key (undocumented endpoint) |
| Alibaba Cloud Balance | — | Account-level available balance (Model Studio pay-as-you-go), AccessKey ID + Secret; in-app RAM least-privilege guide |
| Claude Subscription | — | Pro / Max multi-window usage, **no key**, read-only from local Claude Code login |
| Codex (ChatGPT Subscription) | — | Plus / Pro dual-window usage, **no key**, read-only from local Codex CLI login |
| Gemini Code Assist | — | Per-model-group remaining quota, **no key**, read-only from local Gemini CLI login |
| Antigravity | — | Gemini / Claude / GPT model pools (5h & weekly), **no key**, prefers official CLI with local client fallback |
| Grok Subscription | — | SuperGrok credits usage, **no key**, read-only from local Grok CLI login |

> Subscription & local-client providers (Claude / Codex / Gemini / Antigravity / Grok) never require an API key and never write to or export your local CLI files. Zhipu / Z.ai, OpenCode Go, and several subscription endpoints rely on widely used undocumented contracts; all automated tests are fully mocked.

</details>

<a id="custom-queries-declarative-templates"></a>
<details>
<summary><strong>Custom Queries: Declarative Templates (Zero-Code JSON)</strong></summary>

Most balance APIs boil down to one GET request + auth header + JSON field extraction ± arithmetic:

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

- `extract` supports a JSONPath subset (`$.a.b[0]`) and constants; `transforms` provides safe arithmetic (multiply / divide / add / sub / round) with zero `eval`.
- `windows` unfolds homogeneous quota arrays; templates are statically validated on save and enforce HTTPS + same-origin with `{{baseUrl}}` (loopback excepted).
- Built-in presets include NewAPI and MicuAPI; runnable examples live in [examples/templates/](examples/templates/) and can be verified with `quota template test`.

</details>

<a id="custom-queries-js-scripts"></a>
<details>
<summary><strong>Custom Queries: JS Scripts (QuickJS Sandbox)</strong></summary>

For cross-field math, loops, or response reshaping, write a two-phase `{request, extract}` script executed inside a QuickJS sandbox while the host performs the HTTP request:

```js
function request() {
  // {{apiKey}} / {{baseUrl}} are substituted by the host — scripts stay secret-free and shareable
  return { url: "{{baseUrl}}/v1/quota", headers: { "Authorization": "Bearer {{apiKey}}" } };
}
function extract(resp) {
  // resp = parsed JSON response; return a single object or a multi-window array
  return [{ plan_name: "week", used: resp.week.used, unit: "%", reset_at: Date.parse(resp.week.reset) }];
}
```

- Sandbox limits: **16 MiB memory**, **5-second CPU cap** per run, no network or filesystem access; echoed secrets in error messages are redacted before truncation.
- Runnable examples live in [examples/scripts/](examples/scripts/), testable with `quota script test` and offline `quota assist`.

</details>

<details>
<summary><strong>Command Line (quota-cli Quick Reference)</strong></summary>

`quota` shares the exact same Rust core, encrypted config, and SQLite history as the GUI. Every command supports `--json` and bilingual output (`--lang zh|en|system`) with three-way exit codes (`0` all succeeded / `1` deterministic failure / `2` transient only):

```text
quota natives                       # list all built-in platforms
quota add                           # interactive wizard (masked key input)
quota query                         # query all enabled entries in parallel
quota query --watch --interval 5    # polling mode (with rolling JSONL logs)
quota history <id>                  # inspect balance/quota history
quota pricing show <id>             # effective off-peak pricing & current period
quota pricing catalog status|update # check or pull pricing catalog updates
quota template test --json          # validate + live-test a JSON template
quota script test --json            # validate + live-test a JS script
quota assist schema|validate|simulate|test  # offline validation & safe testing for AI agents
quota config export <path>          # export transfer package (password or quick tier)
quota config import <path> [--strategy merge|overwrite]  # import config (defaults to merge)
quota clear --yes                   # wipe all user data (--yes required non-interactively)
quota update --check                # check GitHub Releases for updates
quota update login|logout           # GitHub OAuth login/logout for higher update-check quota
```

</details>

<details>
<summary><strong>Security Design & Sensitivity Matrix</strong></summary>

Installed-mode key hierarchy:

```text
OS Credential Vault (Windows Credential Manager / Android Keystore)
  └─ Master key: 32 random bytes, generated on first run, never exported or stored in plaintext
        │ AES-256-GCM
        ▼
Credential fields in ~/.quotatray/config.json (v1:<base64>, versioned & authenticated)
```

- Unique per-machine master key with zero hard-coded secrets; logs and error text always redact secrets before truncation (`sk-****<last4>`); the web UI never receives plaintext keys (writes go through a write-only channel).
- GitHub OAuth update tokens are also encrypted via AES-256-GCM in a dedicated `github_auth.json` file and are never included in transfer packages.

| Data Form | Master Key Location | Sensitivity | Handling |
| --- | --- | --- | --- |
| Installed (default) | OS credential vault, never on disk | Config file is undecipherable off this machine | Safe for standard local backup |
| Portable | `Data/portable.key`, beside ciphertext | Entire `Data/` folder equals plaintext credentials | Never upload / commit / share; rotate all keys if leaked |
| Transfer · Password tier (v3, recommended) | Derived via Argon2id from passphrase; never stored in file | Depends on passphrase strength | Safe to store in cloud drives |
| Transfer · Quick tier | Fresh 32-byte one-time key embedded in package | Equals plaintext credentials | Delete immediately after migration |

- Clearing all data (**Settings → Data management** or `quota clear`) removes entries, encrypted credentials, GitHub login state, pricing overrides, and history while keeping the master key and app preferences; it is not a filesystem-level secure-erase guarantee.

</details>

<details>
<summary><strong>Update Checks, Build from Source & Workspace Cleanup</strong></summary>

**Update checks & rate-limit resilience**

- Checks GitHub Releases via a direct-first, proxy-fallback dual channel and persists `ETag` (`304 Not Modified` consumes zero API quota).
- On shared proxy/TUN exits hitting GitHub's 60 req/hr anonymous limit, sign in via **Settings → Update** or `quota update login` (GitHub OAuth Device Flow, public read-only scope) to raise your personal quota to **5,000 req/hr**.
- When GitHub issues a refresh token, QuotaTray stores it encrypted and renews access during update checks. If your previous sign-in has expired, sign in once after upgrading. Temporary network failures leave your credentials in place for the next check.

**Build from source** (requires Rust ≥ 1.88, Node.js, pnpm):

```powershell
# 1. Build desktop NSIS installer
cd apps/quota-desktop
pnpm install
pnpm tauri build

# 2. Bundle Windows x64 installer + portable zip from repo root
cd ../..
.\package

# 3. Windows on ARM Preview zips (requires ARM64 MSVC + clang toolchain)
.\package -Arch arm64

# 4. Build CLI only
cargo build -p quota-cli --release
```

**Clean the development workspace** (allowlist-only, never touches source or `.git`):

```powershell
.\clean 1              # Light: incremental & Vite caches
.\clean 2              # Standard: also removes target/debug; keeps release
.\clean 3              # Deep: removes full target and node_modules
.\clean 3 -WhatIf      # Preview targets without deleting
```

</details>

---

## Boundaries & Docs

- **Local threat model**: OS vault security matches browser-saved passwords; same-user local malware or memory inspection is outside a desktop utility's defense perimeter.
- **SiliconFlow CN upstream status**: The official CN `/v1/user/info` endpoint was discontinued upstream (HTTP 410); QuotaTray surfaces this clearly rather than blaming your API key. Global accounts remain unaffected.
- **Antigravity usage notice**: Official CLI access depends on your account tier's authorization. If using the local client debugging-port fallback (`--remote-debugging-port=0`), other same-user local processes can reach that port while enabled; remove the flag and restart when no longer needed. See the [Antigravity setup guide](docs/guide/en/antigravity-setup-guide.md).
- **Preview platforms**: Windows on ARM and Android builds have not yet completed a full physical-device matrix and remain Preview.

### Roadmap

- [x] Zero-WebView2 idle tray footprint (~4 MB) & on-demand window lifecycle
- [x] QuickJS sandbox scripts, AI Assist debugging & dual-tier encrypted migration
- [x] Data-only pricing catalog auto-updates, dual-marker usage analytics & GitHub OAuth update checks
- [ ] More built-in platforms
- [ ] Seamless desktop auto-install updates
- [ ] Full physical-device acceptance for Windows on ARM & Android

### Documentation Index

| Topic | Link |
| --- | --- |
| Full release history (ZH) | [CHANGELOG.md](CHANGELOG.md) |
| Android Preview notes & build guide (ZH) | [docs/Android端预览版说明.md](docs/Android端预览版说明.md) |
| Alibaba Cloud RAM least-privilege setup guide | [docs/guide/en/aliyun-balance-setup-guide.md](docs/guide/en/aliyun-balance-setup-guide.md) |
| Antigravity setup guide | [docs/guide/en/antigravity-setup-guide.md](docs/guide/en/antigravity-setup-guide.md) |
| Pricing catalog maintenance guide (ZH) | [docs/定价目录维护指南.md](docs/定价目录维护指南.md) |
| Template & JS script examples | [examples/templates/](examples/templates/) · [examples/scripts/](examples/scripts/) |

## Acknowledgements & License

The unified result model and dual-track error classification borrow from [cc-switch](https://github.com/farion1231/cc-switch) (MIT licensed). Thanks for open-sourcing it.

Released under the [MIT](LICENSE) License © 2026 ONEGAYI.
