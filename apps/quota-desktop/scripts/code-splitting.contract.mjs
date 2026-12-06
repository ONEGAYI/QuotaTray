import assert from "node:assert/strict";
import { readFile, stat } from "node:fs/promises";
import test from "node:test";

// 用 pnpm build 同一次生成的模块图与磁盘产物，不在压缩文本里猜测模块名。
const dist = new URL("../dist/", import.meta.url);
// node_modules 只读的工作树可指定本次 Vite 构建写入自定义 cacheDir 的清单。
const report = process.env.QUOTA_BUNDLE_REPORT ?? new URL("../node_modules/.vite/quota-bundle.json", import.meta.url);
const { hoverModules, chunks } = JSON.parse(await readFile(report, "utf8"));
const byFile = new Map(chunks.map((chunk) => [chunk.name, chunk]));
const editor = /\/node_modules\/(?:@uiw\/react-codemirror|@codemirror\/[^/]+)\//;
const isHeavy = (id) => editor.test(id) || /\/(?:UsageStatsPage|EditDialog|SettingsDialog|AvatarDialog|GuideViewer)\.tsx$|\/docs\/guide\/.*\.md/.test(id);

function closure(...roots) {
  const seen = new Set(roots);
  for (const name of seen) {
    for (const dep of byFile.get(name).imports) seen.add(dep);
  }
  return [...seen];
}
const modules = (files) => files.flatMap((name) => byFile.get(name).modules);

test("悬停面板源码的同步依赖不含主窗、编辑器、统计页与指引", () => {
  assert.ok(hoverModules.some((id) => id.endsWith("/src/components/HoverPanel.tsx")));
  assert.deepEqual(hoverModules.filter((id) => isHeavy(id) || id.endsWith("/App.tsx")), []);
});

test("磁盘产物按入口和功能拆包；冷启动的全部同步块不含重型模块", async () => {
  function dynamicEntry(page) {
    const chunk = chunks.find((c) => c.dynamic && c.modules.some((id) => id.endsWith(`/${page}.tsx`)));
    assert.ok(chunk, `${page} 缺少独立的按需入口`);
    return chunk.name;
  }
  const pages = ["App", "HoverPanel", "UsageStatsPage", "EditDialog", "SettingsDialog", "AvatarDialog"];
  assert.equal(new Set(pages.map(dynamicEntry)).size, pages.length);
  for (const { name, bytes } of chunks) {
    assert.match(name, /^assets\/.*\.js$/);
    assert.equal((await stat(new URL(name, dist))).size, bytes);
  }
  const bootstrap = chunks.find((c) => c.entry).name;
  for (const page of ["HoverPanel", "App"]) {
    const files = closure(bootstrap, dynamicEntry(page));
    assert.deepEqual(modules(files).filter(isHeavy), []);
    const other = page === "App" ? "HoverPanel" : "App";
    assert.ok(!files.includes(dynamicEntry(other)), `${page} 不应加载 ${other}`);
    const bytes = files.reduce((sum, name) => sum + byFile.get(name).bytes, 0);
    console.log(`${page} 首屏 JS：${bytes} B（${files.join("、")}）`);
  }
  const editFiles = closure(dynamicEntry("EditDialog"));
  assert.ok(!editFiles.includes(dynamicEntry("GuideViewer")), "普通编辑表单不应同步加载配置指引正文");
  assert.deepEqual(modules(editFiles).filter((id) => editor.test(id)), [],
    "打开普通账户编辑表单不应加载代码编辑器");
});
