# Antigravity Quota Setup Guide

This guide explains how to configure QuotaTray to monitor your local **Antigravity** subscription quotas (including 5-hour and weekly pools across Gemini, Claude / GPT, and related model groups).

QuotaTray does not read OAuth credentials. It runs the signed-in official Antigravity CLI or connects to the signed-in desktop client over loopback.

## Choose a quota source

### Keep refreshing with the Antigravity window closed

Check the regional and plan limits in [Google's Antigravity FAQ](https://antigravity.google/docs/faq) first. Google does not support third-party applications wrapping the headless CLI on consumer plans. Enable this source only if your account is authorized to use it this way.

1. [Install or update the standalone Antigravity CLI](https://antigravity.google/docs/cli/tutorial/) and sign in with the same Google account as the desktop app. QuotaTray uses the default installation path: `%LOCALAPPDATA%\agy\bin\agy.exe` on Windows or `~/.local/bin/agy` on macOS and Linux. A same-named desktop launcher is not the official CLI.
2. In QuotaTray, edit the existing Antigravity entry and set **Quota source** to **Prefer the official CLI**. In the QuotaTray CLI, enable it in the `quota add` or `quota edit` wizard, or use `"prefer_antigravity_cli": true` in the entry's JSON.
3. Click **Refresh**. When the official CLI can read your quotas, the desktop window and debug port are not needed.

### Desktop queries and fallback order

When the official CLI is not enabled or cannot return quotas, QuotaTray tries these sources in order:

1. **Local language server**: Some older desktop versions support this without extra setup.
2. **Desktop main window**: On **Antigravity v2.34.0+**, enable the debug port below and keep one signed-in local main window open.

---

## Enable the debug port for desktop fallback

### Windows (Desktop / Start Menu Shortcut)

Install Antigravity in a local directory. QuotaTray checks the listening executable's product information and installation layout; a digital signature is not required on Windows. Copies in temporary folders, Downloads, or network shares are not supported.

1. Right-click your **Antigravity** shortcut on the Desktop or Start Menu and open **Properties** (for Start Menu pinned items, choose **Open file location** first);
2. Under the **Shortcut** tab, append a space and `--remote-debugging-port=0` to the end of **Target** outside the closing quote (see example below);
3. Click **OK** to save;
4. **Fully quit Antigravity** (including any background tray icon in the notification area);
5. Relaunch Antigravity from the modified shortcut.

```text
"C:\Users\<User>\AppData\Local\Programs\antigravity\Antigravity.exe" --remote-debugging-port=0
```

> Security & Disable Note: Passing `--remote-debugging-port=0` opens a local loopback debugger port on your machine; while QuotaTray only performs read-only quota queries, any local process running under your user account can access the debugging bridge while active. To disable it later, remove `--remote-debugging-port=0` from the shortcut and fully restart Antigravity.

### macOS

Move the Google-signed `Antigravity.app` into Applications. Copies in Downloads do not pass verification.

Launch Antigravity from Terminal with `--args` (or wrap it in a launcher script / alias):

```bash
open -na "Antigravity" --args --remote-debugging-port=0
```

### Linux

Use a system package, or have an administrator deploy the official archive to `/opt/Antigravity`. The debug bridge requires a root-owned installation path that regular users cannot modify; copies extracted into a home directory do not pass verification.

1. Edit your `.desktop` launcher entry and insert `--remote-debugging-port=0` on the `Exec=` line right before `%U` or `%F`;
2. Or launch directly from a terminal: `antigravity --remote-debugging-port=0`;
3. Fully close any existing instance and relaunch.

---

## Verify Setup

Once Antigravity has restarted with `--remote-debugging-port=0` and signed in, Electron creates a `DevToolsActivePort` file at:

- **Windows**: `%APPDATA%\Antigravity\DevToolsActivePort`
- **macOS**: `~/Library/Application Support/Antigravity/DevToolsActivePort`
- **Linux**: `~/.config/Antigravity/DevToolsActivePort`

Once the file exists and the local Antigravity main window has loaded, click **Refresh** on the Antigravity card in QuotaTray. The window can be minimized or behind other windows. Closing the last main window stops refreshes through the debug bridge, even if Antigravity is still running in the tray.

---

## Troubleshooting

- **"Antigravity client not detected"**: Open Antigravity, wait for the main window to finish loading, and refresh again.
- **"Debug port not detected"**: **Quit Antigravity completely** (including the tray process) and start it from the shortcut with `--remote-debugging-port=0`.
- **"Debug port configuration found, but no verified local instance"**: The port file may belong to a previous run, or the running copy may not meet the installation requirements above. Check that your shortcut points to the intended installation, fully quit Antigravity, then reopen it from that shortcut and refresh.
- **"No main window available for quota checks"**: If you closed Antigravity to the tray, reopen it from there. If the window is already open but minimized or behind another window, bring it forward, wait for it to load, and refresh again.
- **The official CLI or desktop app reports that your location is unsupported**: Check Antigravity availability and the region associated with your account in [Google's FAQ](https://antigravity.google/docs/faq). If your account region is incorrect, follow Google's correction process. If you use a network proxy, check that it works and that TUN mode is enabled. If both are in place, a check in the client itself may be blocking access. Ask your AI: “I have enabled a proxy, but Antigravity still says it is unavailable in my region. How can I resolve this?” The same steps apply if you see the error only in Antigravity's own window.
- **The CLI eligibility check failed, or the CLI returned no quota data**: Run `/usage` in the official CLI to check its message. Check the CLI sign-in only if it asks you to sign in. QuotaTray falls back automatically if a desktop source is available.
- **The desktop app reports another account eligibility error**: Follow the specific message in the app and [Google's FAQ](https://antigravity.google/docs/faq). QuotaTray's “No main window available for quota checks” is a window connection problem, not an eligibility error.
- **Stopped working after an in-app update**: Auto-updates can relaunch Antigravity without shortcut flags or overwrite Start Menu shortcuts; check the shortcut target and relaunch once.
- **Already using Obsidian Prism**: If another local plugin already adds `--remote-debugging-port=0` to your shortcut, no extra setup is required. Keep an Antigravity main window open.
- **Desktop only**: This integration requires the official local Antigravity CLI or desktop client and is not available on Android.
