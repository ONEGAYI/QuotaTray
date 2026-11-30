import { describe, expect, it } from "vitest";
import { parseGuideInline, parseGuideMd } from "./guideMd";
import { GUIDE_DOCS } from "./guideDocs";

describe("parseGuideInline", () => {
  it("契约：纯文本原样通过", () => {
    expect(parseGuideInline("普通文本")).toEqual([{ kind: "text", text: "普通文本" }]);
  });

  it("契约：**粗体** 与 `代码` 解析", () => {
    expect(parseGuideInline("**重点**")).toEqual([{ kind: "strong", text: "重点" }]);
    expect(parseGuideInline("`sk-` 开头")).toEqual([
      { kind: "code", text: "sk-" },
      { kind: "text", text: " 开头" },
    ]);
  });

  it("契约：[链接](href) 与 ![图片](src) 解析", () => {
    expect(parseGuideInline("见[控制台](https://example.com)")).toEqual([
      { kind: "text", text: "见" },
      { kind: "link", text: "控制台", href: "https://example.com" },
    ]);
    expect(parseGuideInline("![截图](assets/bundle/a.png)")).toEqual([
      { kind: "image", alt: "截图", src: "assets/bundle/a.png" },
    ]);
  });

  it("契约：未闭合标记整段回退纯文本，不丢字", () => {
    expect(parseGuideInline("**未闭合")).toEqual([{ kind: "text", text: "**未闭合" }]);
    expect(parseGuideInline("`未闭合")).toEqual([{ kind: "text", text: "`未闭合" }]);
    expect(parseGuideInline("[无括号目标")).toEqual([{ kind: "text", text: "[无括号目标" }]);
  });

  it("契约：空目标与含括号目标不按链接处理（回退文本）", () => {
    expect(parseGuideInline("[文本]()")).toEqual([{ kind: "text", text: "[文本]()" }]);
    expect(parseGuideInline("[文本](a(b))")).toEqual([{ kind: "text", text: "[文本](a(b))" }]);
  });
});

describe("parseGuideMd", () => {
  it("契约：标题 h1–h3 / 段落 / 分隔线", () => {
    const blocks = parseGuideMd("# 主标题\n\n正文段落。\n\n---\n\n## 二级\n\n### 三级");
    expect(blocks.map((b) => b.kind)).toEqual([
      "heading",
      "paragraph",
      "hr",
      "heading",
      "heading",
    ]);
    expect(blocks[0]).toMatchObject({ level: 1 });
  });

  it("契约：有序/无序列表连续项合并为单块", () => {
    const md = "1. 第一项\n2. 第二项\n\n- 甲\n- 乙\n* 丙";
    const [ordered, unordered] = parseGuideMd(md);
    expect(ordered).toMatchObject({ kind: "list", ordered: true });
    if (ordered.kind === "list") expect(ordered.items).toHaveLength(2);
    expect(unordered).toMatchObject({ kind: "list", ordered: false });
    if (unordered.kind === "list") expect(unordered.items).toHaveLength(3);
  });

  it("契约：引用块连续行合并，> 前缀剥离", () => {
    const blocks = parseGuideMd("> 阅读提示\n> 第二行\n\n正文");
    expect(blocks[0]).toMatchObject({ kind: "quote" });
    if (blocks[0].kind === "quote") {
      expect(blocks[0].lines).toEqual([{ kind: "text", text: "阅读提示" }, { kind: "text", text: "第二行" }]);
    }
  });

  it("契约：围栏代码块整段保留，语言标注忽略，内部标记不解析", () => {
    const blocks = parseGuideMd("```json\n{\"a\": \"**not bold**\"}\n```\n\n正文");
    expect(blocks[0]).toEqual({ kind: "code", text: '{"a": "**not bold**"}' });
  });

  it("契约：子集外语法按普通文本回退——单星斜体、h4+、嵌套标记不解析", () => {
    // 单星 *斜体* 不在子集内：整行按段落处理，星号原样保留
    expect(parseGuideMd("*斜体*")).toEqual([
      { kind: "paragraph", inline: [{ kind: "text", text: "*斜体*" }] },
    ]);
    // 四级标题不在子集内：回退为段落文本
    expect(parseGuideMd("#### 四级")).toEqual([
      { kind: "paragraph", inline: [{ kind: "text", text: "#### 四级" }] },
    ]);
    // 粗体内不嵌套行内代码：反引号字面保留、不丢字
    expect(parseGuideInline("**能用 `sk-` 吗**")).toEqual([
      { kind: "strong", text: "能用 `sk-` 吗" },
    ]);
    // 图片未闭合（无括号目标）：逐字回退
    expect(parseGuideInline("![截图 缺失")).toEqual([{ kind: "text", text: "![截图 缺失" }]);
  });

  it("契约：连字符序列 '-' 仍是列表标记，'- - -' 解析为嵌套内容的列表项", () => {
    // '- - -'：首个 '- ' 是列表标记，内容 '- -'；不与分隔线 '---' 混淆
    const blocks = parseGuideMd("- - -");
    expect(blocks[0]).toMatchObject({ kind: "list", ordered: false });
  });

  it("契约：有序列表编号原样透传语义（ol 原生计数，起始号非 1 不校正）", () => {
    const blocks = parseGuideMd("3. 第三\n4. 第四");
    expect(blocks[0]).toMatchObject({ kind: "list", ordered: true });
    if (blocks[0].kind === "list") expect(blocks[0].items).toHaveLength(2);
  });

  it("契约：段内多行以空格合并；CRLF 兼容", () => {
    const blocks = parseGuideMd("第一行\r\n第二行\r\n\r\n下一段");
    expect(blocks[0]).toMatchObject({ kind: "paragraph" });
    if (blocks[0].kind === "paragraph") {
      expect(blocks[0].inline).toEqual([{ kind: "text", text: "第一行 第二行" }]);
    }
  });

  it("契约：真实文档冒烟——两语言阿里云指引可全量解析且首块为 h1", () => {
    const docs = {
      zh: GUIDE_DOCS.zh["aliyun-balance-setup-guide.md"],
      en: GUIDE_DOCS.en["aliyun-balance-setup-guide.md"],
    } as const;
    for (const [lang, doc] of Object.entries(docs)) {
      expect(doc, `语言 ${lang} 缺少指引文档`).toBeTruthy();
      const blocks = parseGuideMd(doc);
      expect(blocks[0]).toMatchObject({ kind: "heading", level: 1 });
      // 子集覆盖自查：真实文档至少用到标题/列表/引用/代码行内标记
      const kinds = new Set<string>(blocks.map((b) => b.kind));
      for (const expected of ["heading", "list", "quote", "paragraph"]) {
        expect(kinds.has(expected), `${lang} 文档缺少块级 ${expected}`).toBe(true);
      }
    }
  });

  it("契约：双语 Antigravity 指引的 Windows 步骤保持连续 5 项有序列表并含安全关闭说明", () => {
    const docs = {
      zh: GUIDE_DOCS.zh["antigravity-setup-guide.md"],
      en: GUIDE_DOCS.en["antigravity-setup-guide.md"],
    } as const;
    for (const [lang, doc] of Object.entries(docs)) {
      expect(doc, `语言 ${lang} 缺少 Antigravity 指引`).toBeTruthy();
      const blocks = parseGuideMd(doc);
      expect(blocks[0]).toMatchObject({ kind: "heading", level: 1 });
      const orderedLists = blocks.filter(
        (b): b is Extract<(typeof blocks)[number], { kind: "list" }> =>
          b.kind === "list" && b.ordered,
      );
      expect(
        orderedLists.some((list) => list.items.length >= 5),
        `${lang} Windows 有序列表被代码块打断，未形成连续 5 步`,
      ).toBe(true);
      expect(doc).toContain("--remote-debugging-port=0");
    }
  });
});
