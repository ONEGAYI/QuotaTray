# docs/assets/bundle — 随应用打包的指引图片资产

配置指引文档（`docs/guide/*.md`）引用的图片统一放本目录。构建时由前端
`src/components/guideDocs.ts` 经 vite `import.meta.glob("…?url")` 收集并
复制进应用资产（哈希命名），文档内引用与打包产物名自动解耦。

## 引用约定

- 文档内写相对仓库 `docs/` 的路径：`![截图说明](assets/bundle/文件名.png)`
- 支持扩展名：`png` / `jpg` / `jpeg` / `svg` / `webp`
- `webdav-pair-{zh,en}.webp`：QuotaTray Android 调试版配对表单实截（API 36.1 模拟器，未填写账号与凭据），仅裁取表单区域。
- `jianguoyun-*.jpg`：2026-12-17 在 Codex 内置浏览器实拍的坚果云网页局部，依次为账户菜单、安全选项和转至客户端的提示；中英文指引共用。
- `jianguoyun-04-windows-manage.png`、`jianguoyun-05-windows-add.png`：用户提供的坚果云 Windows 7.2.12 实拍控件裁图，仅含管理入口和添加应用密码按钮。
- 文件缺失时指引页渲染「图片缺失」占位，不阻塞文档

## 注意

- 只放指引文档实际引用的图片，不放无关素材（本目录内容会全部进包）
- 敏感信息（密钥、账号 ID、真实余额）入图前必须脱敏
