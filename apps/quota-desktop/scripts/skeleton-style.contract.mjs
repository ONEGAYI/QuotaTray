import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";

const read = (path) => readFile(new URL(path, import.meta.url), "utf8");
const css = (await read("../src/index.css")).replace(/\/\*[\s\S]*?\*\//g, "");
const spec = "../../../.agents/skills/frontend-style-spec/";

// 取平坦声明块，包含媒体查询中的选择器；不把样式表其他组件的旧色值算作骨架回归。
function skeletonRules(source) {
  return [...source.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
    .filter(([, selector]) => selector.includes(".qt-skeleton-"));
}

test("T-019 骨架底纹与高光取自成对主题令牌，不引入固定颜色或圆角", () => {
  const rules = skeletonRules(css);
  assert.ok(rules.length > 0, "缺少骨架规则");
  const body = rules.map(([, , declarations]) => declarations).join("\n");
  assert.doesNotMatch(body, /#[\da-f]{3,8}\b|\brgba?\s*\(/i);
  assert.match(body, /color-mix\(in srgb,\s*var\(--qt-[\w-]+\)\s+[\d.]+%,\s*transparent\)/);
  const theme = (selector) => css.match(new RegExp(selector + "\\s*\\{([^}]+)\\}"))[1];
  const light = theme(":root");
  const dark = theme(":root\\.dark");
  for (const [, token] of body.matchAll(/var\((--qt-(?!radius-|dur-)[\w-]+)\)/g)) {
    assert.ok(light.includes(token + ":") && dark.includes(token + ":"), `${token} 须明暗成对`);
  }
  for (const [, radius] of body.matchAll(/border-radius:\s*([^;}]*)/g)) {
    assert.match(radius.trim(), /^(?:var\(--qt-radius-(?:xs|sm|md|lg|xl)\)|999px)$/);
  }
});

test("扫光为业务循环，真实内容用标准时长淡入；减弱动效时两者均关闭", () => {
  const normal = skeletonRules(css);
  function animates(rules, selector, animation) {
    return rules.some(([, selectors, declarations]) =>
      selectors.split(",").some((s) => s.trim() === selector) && animation.test(declarations));
  }
  const shimmer = ".qt-skeleton-block::after";
  const reveal = ".qt-skeleton-reveal";
  assert.match(css, /@keyframes\s+qt-skeleton-shimmer\s*\{/);
  assert.ok(animates(normal, shimmer, /animation:\s*qt-skeleton-shimmer\s+[\d.]+s\s+linear\s+infinite/));
  assert.ok(animates(normal, reveal, /animation:\s*qt-skeleton-reveal\s+var\(--qt-dur-2\)/));
  const reduced = [...css.matchAll(/@media\s*\(prefers-reduced-motion:\s*reduce\)\s*\{((?:[^{}]|\{[^{}]*\})*)\}/g)]
    .flatMap(([, group]) => skeletonRules(group));
  for (const selector of [shimmer, reveal]) {
    assert.ok(animates(reduced, selector, /animation:\s*none\s*;/), `${selector} 未关闭动画`);
  }
});

test("悬停窗保留色谱底色，只淡入内容，圆环与正文共用尺寸", async () => {
  const shell = await read("../src/shell.css");
  assert.doesNotMatch(css, /body\.qt-hover-body\s*\{[^}]*background:\s*transparent/);
  assert.match(shell, /\.qt-hover-panel\.qt-skeleton-reveal\s*\{[^}]*animation:\s*none/);
  assert.match(shell, /\.qt-hover-panel\.qt-skeleton-reveal\s*>\s*\*\s*\{[^}]*animation:\s*qt-skeleton-reveal/);
  assert.match(css, /\.qt-hover-ring,\s*\.qt-skeleton-ring\s*\{[^}]*width:\s*58px;[^}]*height:\s*58px/);
});

test("首帧模块无原生 title，且样式索引指向 T-019 正文", async () => {
  assert.doesNotMatch(await read("../src/components/Skeleton.tsx"), /\btitle\s*=/i);
  const ref = "references/common-ui/skeleton.md";
  const index = await read(spec + "SKILL.md");
  assert.ok(index.split("\n").some((line) => line.startsWith("| T-019 |") && line.includes(`(${ref})`)));
  assert.match(await read(spec + ref), /^# T-019 闪光骨架屏/m);
});
