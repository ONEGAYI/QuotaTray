# Antigravity 额度监控配置指引

本指引说明如何让 QuotaTray 读取本机 **Antigravity** 订阅额度（包含 Gemini、Claude / GPT 等模型池的 5 小时窗口与周限）。

QuotaTray 不读取 OAuth 凭据。它调用已登录的官方 Antigravity CLI，或通过本机回环连接已登录的桌面客户端。

## 选择额度来源

### 关掉 Antigravity 主窗口后继续刷新

启用前请核对 [Google 官方 FAQ](https://antigravity.google/docs/faq) 中的地区和套餐限制。Google 不支持在消费版套餐下由第三方应用封装无界面 CLI；仅在账号获准使用此方式时启用。

1. 按 [Google 官方指引](https://antigravity.google/docs/cli/tutorial/) 安装或更新独立的 **Antigravity CLI**，并用与桌面端相同的 Google 账号登录。QuotaTray 使用官方默认安装位置：Windows 为 `%LOCALAPPDATA%\agy\bin\agy.exe`，macOS 和 Linux 为 `~/.local/bin/agy`。Windows 上的同名桌面启动脚本不能代替这个二进制。
2. 在 QuotaTray 编辑 Antigravity 条目，将 **额度来源** 设为 **优先使用官方 CLI**。仍是同一个条目，不需要重复添加。使用 QuotaTray CLI 时，可在 `quota add` 或 `quota edit` 的向导中启用，也可在条目 JSON 中设置 `"prefer_antigravity_cli": true`。
3. 点击 **手动刷新**。官方 CLI 查询正常时，不需要打开桌面 Antigravity 主窗口或调试端口。

### 桌面查询与回退顺序

未启用官方 CLI，或 CLI 暂时不可用时，QuotaTray 按以下顺序查询：

1. **本地语言服务直连**：部分旧版客户端支持此方式，无需额外设置。
2. **桌面主窗口**：**Antigravity v2.34.0 及以上版本**需按下文开启调试端口，并保留一个已登录的本机主窗口。

---

## 配置步骤（为桌面回退启用调试端口）

### Windows（桌面 / 开始菜单快捷方式）

请将 Antigravity 安装到本机目录。QuotaTray 会核对监听进程对应程序的产品信息和安装布局，不要求 EXE 带有数字签名。临时目录、下载目录和网络共享中的副本不受支持。

1. 右键点击桌面或开始菜单中的 **Antigravity** 快捷方式，选择 **属性**（开始菜单条目需先选 **打开文件位置** 再右键快捷方式）；
2. 切换到 **快捷方式** 选项卡，在 **目标** 输入框末尾先加一个空格，再追加 `--remote-debugging-port=0`（注意参数写在双引号外侧，参考下方示例）；
3. 点击 **确定** 保存（若提示管理员权限则确认继续）；
4. **彻底退出 Antigravity**（检查右下角系统托盘，确保所有窗口与后台托盘都已关闭）；
5. 从刚才修改过的快捷方式重新启动 Antigravity。

```text
"C:\Users\<用户名>\AppData\Local\Programs\antigravity\Antigravity.exe" --remote-debugging-port=0
```

> 安全与停用说明：开启 `--remote-debugging-port=0` 后，Antigravity 会在本机回环端口开放调试接口；QuotaTray 仅调用只读额度接口，但任意本机同用户进程在端口开启期间均可访问该调试端口。如不再需要，从快捷方式移除 `--remote-debugging-port=0` 并彻底重启 Antigravity 即可停用。

### macOS

将 Google 签名的 `Antigravity.app` 放入「应用程序」文件夹。下载目录中的副本不会通过校验。

在终端中通过 `--args` 传递参数启动即可（也可保存为自动操作脚本或别名）：

```bash
open -na "Antigravity" --args --remote-debugging-port=0
```

### Linux

请使用系统软件包安装，或由管理员将官方压缩包部署到 `/opt/Antigravity`。调试通道要求安装路径归 root 所有且不可由普通用户写入；在家目录解压的副本不会通过核验。

1. 编辑对应的 `.desktop` 启动器文件，在 `Exec=` 一行的占位符（如 `%U` 或 `%F`）前加上 `--remote-debugging-port=0`；
2. 或者直接在终端中带参数启动：`antigravity --remote-debugging-port=0`；
3. 彻底关闭旧进程后重新启动一次使其生效。

---

## 如何验证是否已配置成功

Antigravity 带参数重启并登录后，本机目录中应生成 `DevToolsActivePort` 文件：

- **Windows**：`%APPDATA%\Antigravity\DevToolsActivePort`
- **macOS**：`~/Library/Application Support/Antigravity/DevToolsActivePort`
- **Linux**：`~/.config/Antigravity/DevToolsActivePort`

确认该文件存在、Antigravity 本机主窗口已加载后，回到 QuotaTray 卡片点击 **手动刷新**。主窗口可以最小化，不必保持在前台；如果关闭了最后一个主窗口，即使 Antigravity 仍在托盘运行，新版调试通道也不能刷新额度。

---

## 常见问题

- **提示「未检测到运行中的 Antigravity 客户端」**：请先打开 Antigravity 并等待主窗口加载完毕，再在 QuotaTray 中刷新。
- **提示「未检测到调试端口」**：先确认已**彻底退出托盘进程并重启**，且实际使用了带 `--remote-debugging-port=0` 的快捷方式。
- **提示「找到调试端口配置，但未能确认本机实例」**：端口文件可能来自上一次运行，或者当前运行的副本不符合上面的安装要求。确认快捷方式指向要使用的安装，再彻底退出 Antigravity，从该快捷方式重新启动后刷新。
- **提示「未找到可查询的主窗口」**：如果已关闭到托盘，请从托盘重新打开。如果窗口已开着但在后台或已最小化，可先恢复到前台，等页面加载完成后再刷新。
- **官方 CLI 或桌面客户端报告当前地区不可用**：按 [Google 官方 FAQ](https://antigravity.google/docs/faq) 核对服务支持地区及账号关联地区。如果关联信息有误，按 Google 的流程申请更正。如果你使用网络代理，请检查代理是否可用、是否开启 TUN 模式。若都已确认但仍不可用，可能是客户端本身的校验拦截。请询问你的 AI：“我已经开启了代理，但是Antigravity仍显示地区不可用，如何解决”。即使错误只出现在 Antigravity 自己的窗口中，也可以按上述步骤排查。
- **官方 CLI 的资格检查未通过 / CLI 未返回可用额度**：在官方 CLI 中执行 `/usage` 查看具体提示。只有明确提示需要登录时，才需要检查 CLI 的登录状态。桌面查询仍可用时，QuotaTray 会自动回退。
- **桌面客户端报告其他账号资格错误**：以客户端显示的具体原因和 [Google 官方 FAQ](https://antigravity.google/docs/faq) 为准。「未找到可查询的主窗口」是窗口连接问题，不是资格错误。
- **应用内更新后突然失效**：Antigravity 自动更新有时会以无参方式直接拉起新版本进程，或覆盖菜单快捷方式；按上述步骤重新通过带参数的快捷方式启动一次即可恢复。
- **已接入 Obsidian Prism 等同类插件**：若插件已修改过快捷方式参数，无需重复修改，保留 Antigravity 主窗口即可。
- **仅支持桌面端**：本功能依赖本机的官方 Antigravity CLI 或桌面客户端，Android 端无法使用。
