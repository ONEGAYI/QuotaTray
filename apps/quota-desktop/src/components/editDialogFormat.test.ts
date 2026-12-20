import { expect, it } from "vitest";
import { formatSource } from "./editDialogFormat";

it("模板排版只动空白，保留重复键、精确数字、占位符，不掩盖非法 JSON", async () => {
  const src = '{"a":1,"a":9007199254740993,"s":"{{apiKey}}"}';
  const out = await formatSource(src, "template", 6);
  expect(out.text).toContain('\n  "a": 1,');
  expect(out.text).toContain('9007199254740993');
  expect(out.text).toContain('{{apiKey}}');
  await expect(formatSource('{"a":1,}', "template", 0)).rejects.toThrow();
});

it("脚本格式化不求值，保留注释、正则和模板字符串，映射光标，拒绝残缺语句", async () => {
  const src = "// example\nfunction request(){return {url:`{{baseUrl}}/${/x/.source}`}}";
  const out = await formatSource(src, "script", src.indexOf("url"));
  expect(out.text).toContain("function request() {\n  return");
  expect(out.text).toContain("// example");
  expect(out.text).toContain("`{{baseUrl}}/${/x/.source}`");
  expect(out.text.slice(out.cursor, out.cursor + 3)).toBe("url");
  await expect(formatSource("function request( {", "script", 0)).rejects.toThrow();
});
