import { Suspense } from "react";
import { useLang, type UiLang } from "../i18n";
import { lazyChunk } from "./ChunkErrorBoundary";
import { Button, DialogShell } from "./ui";

const Body = lazyChunk(async () => (await import("./GuideViewer")).GuideViewer);

/** 指引先占据一层返回历史；正文加载、失败和重试都不卸载壳层或下方的编辑草稿。 */
export function GuideDialog({ lang, docKey, onClose }: { lang: UiLang; docKey: string; onClose: () => void }) {
  const { t } = useLang();
  return <DialogShell title={t("edit.guideButton")} onClose={onClose} closeLabel={t("titlebar.close")}
    size="lg" className="qt-dialog-guide" footer={<Button onClick={onClose}>{t("common.close")}</Button>}>
    <Suspense fallback={<p role="status" aria-busy="true">{t("app.loading")}</p>}>
      <Body lang={lang} docKey={docKey} />
    </Suspense>
  </DialogShell>;
}
