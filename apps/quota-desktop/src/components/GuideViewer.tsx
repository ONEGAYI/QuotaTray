// 配置指引正文：只在打开后加载 Markdown、图片和解析器；返回键由外层 GuideDialog 管理。
import { useMemo, useState } from "react";
import { api } from "../api";
import { useLang, type UiLang } from "../i18n";
import { GUIDE_DOCS, bundleImageSrc } from "./guideDocs";
import { parseGuideMd, type GuideBlock, type GuideInline } from "./guideMd";

export function GuideViewer({
  lang,
  docKey,
}: {
  lang: UiLang;
  docKey: string;
}) {
  const { t } = useLang();
  // 行内外链打开失败提示（白名单拒绝/系统拉起失败；ProviderCard 同款语义）
  const [linkError, setLinkError] = useState(false);
  const content = GUIDE_DOCS[lang][docKey];
  const blocks = useMemo(() => parseGuideMd(content ?? ""), [content]);

  return (
    <>
      {linkError && <p className="qt-inline-error">{t("card.consoleOpenFailed")}</p>}
      {content ? (
        <div className="qt-guide-content">
          {blocks.map((block, i) => (
            <GuideBlockView
              key={i}
              block={block}
              onOpenLink={(href) => {
                setLinkError(false);
                api.openConsoleUrl(href).catch(() => setLinkError(true));
              }}
            />
          ))}
        </div>
      ) : (
        <p className="qt-inline-error">{t("edit.guideDocMissing")}</p>
      )}
    </>
  );
}

function GuideBlockView({
  block,
  onOpenLink,
}: {
  block: GuideBlock;
  onOpenLink: (href: string) => void;
}) {
  switch (block.kind) {
    case "heading": {
      // 文档内 h1/h2/h3 → 弹窗内 h2/h3/h4
      const Tag = block.level === 1 ? "h2" : block.level === 2 ? "h3" : "h4";
      return (
        <Tag className="qt-guide-h">
          <InlineTokens tokens={block.inline} onOpenLink={onOpenLink} />
        </Tag>
      );
    }
    case "paragraph":
      return (
        <p className="qt-guide-p">
          <InlineTokens tokens={block.inline} onOpenLink={onOpenLink} />
        </p>
      );
    case "list": {
      const items = block.items.map((item, i) => (
        <li key={i}>
          <InlineTokens tokens={item} onOpenLink={onOpenLink} />
        </li>
      ));
      return block.ordered ? (
        <ol className="qt-guide-list">{items}</ol>
      ) : (
        <ul className="qt-guide-list">{items}</ul>
      );
    }
    case "code":
      return (
        <pre className="qt-guide-code">
          <code>{block.text}</code>
        </pre>
      );
    case "quote":
      return (
        <blockquote className="qt-guide-quote">
          <InlineTokens tokens={block.lines} onOpenLink={onOpenLink} />
        </blockquote>
      );
    case "hr":
      return <hr className="qt-guide-hr" />;
  }
}

function GuideImage({ src, alt }: { src: string; alt: string }) {
  const { t } = useLang();
  const [width, setWidth] = useState<number>();
  return (
    <span className="qt-guide-pan">
      <button type="button" className="qt-guide-zoom" aria-expanded={width != null}
        onClick={event => {
          const img = event.currentTarget.querySelector("img");
          if (img) setWidth(width ? undefined : Math.max(img.naturalWidth, img.clientWidth * 1.6));
        }}>
        <img src={src} alt={alt} className="qt-guide-img" loading="lazy" style={{ width }} />
        <span>{t(width ? "guide.shrink" : "guide.zoom")}</span>
      </button>
    </span>
  );
}

function InlineTokens({
  tokens,
  onOpenLink,
}: {
  tokens: GuideInline[];
  onOpenLink: (href: string) => void;
}) {
  const { t } = useLang();
  return (
    <>
      {tokens.map((token, i) => {
        switch (token.kind) {
          case "strong":
            return <strong key={i}>{token.text}</strong>;
          case "code":
            return (
              <code key={i} className="qt-guide-code-inline">
                {token.text}
              </code>
            );
          case "link":
            return (
              <button
                type="button"
                key={i}
                className="qt-guide-link"
                onClick={() => onOpenLink(token.href)}
              >
                {token.text}
              </button>
            );
          case "image": {
            const src = bundleImageSrc(token.src);
            return src ? (
              <GuideImage key={i} src={src} alt={token.alt} />
            ) : (
              <span key={i} className="qt-guide-img-missing">
                {t("edit.guideImageMissing", { alt: token.alt })}
              </span>
            );
          }
          default:
            return <span key={i}>{token.text}</span>;
        }
      })}
    </>
  );
}
