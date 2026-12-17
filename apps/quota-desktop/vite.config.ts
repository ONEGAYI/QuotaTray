import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { defineConfig, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

// 端口契约：desktop:dev（scripts/dev.mjs）探测后注入 QUOTA_DEV_PORT 并同步覆盖
// tauri devUrl；strictPort 保持 true——外层已探测，绑不上即快速失败而非漂移，
// 避免 vite 实际端口与 tauri.conf 的 devUrl 不一致导致窗口空白。
// 手动设置了非法值时显式告警并回退 1420（与 devUrl 缺省一致，保持双端自洽）。
// Tauri 约定：不清屏，构建目标对齐 WebView2。
const rawDevPort = process.env.QUOTA_DEV_PORT;
const parsedDevPort = rawDevPort === undefined ? 1420 : Number(rawDevPort);
const devPortValid =
  Number.isInteger(parsedDevPort) && parsedDevPort >= 1 && parsedDevPort <= 65535;
if (rawDevPort !== undefined && !devPortValid) {
  console.warn(`[vite] QUOTA_DEV_PORT 非法（${rawDevPort}），回退 1420`);
}
const devPort = devPortValid ? parsedDevPort : 1420;

// 拆包契约读取本次生产构建的两张图：源码同步依赖、产物同步块。
// 仅写 Vite 本地缓存，不把模块路径随 Tauri 资产分发，也不用为测试重建 dist。
function bundleInventory(): Plugin {
  let cacheDir: string;
  return {
    name: "quota-bundle-inventory",
    apply: "build",
    configResolved(config) { cacheDir = config.cacheDir; },
    writeBundle(_options, bundle) {
      const root = [...this.getModuleIds()].find((id) => id.endsWith("/src/components/HoverPanel.tsx"));
      const hoverModules = new Set(root ? [root] : []);
      for (const id of hoverModules) {
        this.getModuleInfo(id)?.importedIds.forEach((dep) => hoverModules.add(dep));
      }
      const chunks = Object.values(bundle).flatMap((c) => c.type === "chunk" ? [{
        name: c.fileName, entry: c.isEntry, dynamic: c.isDynamicEntry, imports: c.imports,
        modules: Object.keys(c.modules), bytes: Buffer.byteLength(c.code),
      }] : []);
      mkdirSync(cacheDir, { recursive: true });
      writeFileSync(join(cacheDir, "quota-bundle.json"), JSON.stringify({ hoverModules: [...hoverModules], chunks }));
    },
  };
}

export default defineConfig({
  plugins: [react(), tailwindcss(), bundleInventory()],
  clearScreen: false,
  server: {
    // 指引位于应用根外，dev 与 jsdom 懒加载只额外放行这两处公开资源。
    fs: { allow: [".", "../../docs/guide", "../../docs/assets/bundle"] },
    port: devPort,
    strictPort: true,
  },
  build: {
    target: "chrome110",
  },
});
