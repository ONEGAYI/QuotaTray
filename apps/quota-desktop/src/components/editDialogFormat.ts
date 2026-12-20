// 独立按需块：不在首屏或普通表单引入解析器，不执行用户代码。
export async function formatSource(source: string, kind: "template" | "script", cursor: number) {
  if (kind === "template") JSON.parse(source);
  const [{ formatWithCursor }, babel, estree] = await Promise.all([
    import("prettier/standalone"), import("prettier/plugins/babel"), import("prettier/plugins/estree"),
  ]);
  const { formatted, cursorOffset } = await formatWithCursor(source, {
    parser: kind === "template" ? "json-stringify" : "babel",
    plugins: [babel, estree], cursorOffset: cursor, tabWidth: 2, printWidth: 72,
    embeddedLanguageFormatting: "off",
  });
  const text = formatted.trimEnd();
  return { text, cursor: Math.min(text.length, cursorOffset) };
}
