// 配置指引正文：只在打开后加载 Markdown、图片和解析器；返回键由外层 GuideDialog 管理。
import { ArrowLeft, ArrowRight, Check, Languages } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { api } from "../api";
import { useLang, type UiLang } from "../i18n";
import { GUIDE_DOCS, GUIDE_FOR_PROVIDER, bundleImageSrc, resolveGuideDoc } from "./guideDocs";
import { parseGuideMd, type GuideBlock, type GuideInline } from "./guideMd";
import { Button, SegmentedControl } from "./ui";

export function GuideViewer({ lang, docKey, onClose }: {
  lang: UiLang;
  docKey: string;
  onClose: () => void;
}) {
  const [doc, setDoc] = useState({ lang, key: docKey });
  const zh = doc.lang === "zh";
  const other = zh ? "en" : "zh";
  const options = [
    { id: "webdav", label: zh ? "坚果云" : "Nutstore" },
    { id: "antigravity", label: "Antigravity" },
    { id: "aliyun_bss", label: zh ? "阿里云" : "Aliyun" },
  ].flatMap(({ id, label }) => {
    const target = resolveGuideDoc(id, doc.lang);
    return target ? [{ value: GUIDE_FOR_PROVIDER[id], label, target }] : [];
  });

  return <div className="qt-guide-book" lang={doc.lang}>
    <div className="qt-guide-tools">
      <SegmentedControl value={doc.key} options={options} ariaLabel={zh ? "教程主题" : "Topics"}
        onChange={value => {
          const next = options.find(option => option.value === value);
          if (next) setDoc(next.target);
        }} />
      {GUIDE_DOCS[other][doc.key] && <Button variant="ghost" icon={Languages}
        aria-label={zh ? "切换到英文教程" : "Switch to Chinese"}
        onClick={() => setDoc({ ...doc, lang: other })}>
        {zh ? "EN" : "中文"}
      </Button>}
    </div>
    <GuideReader key={doc.key + doc.lang} lang={doc.lang} content={GUIDE_DOCS[doc.lang][doc.key]} onClose={onClose} />
  </div>;
}

/** 文档保持连续可滚动，目录与前后节按钮共用 Markdown 一级/二级标题锚点。 */
function GuideReader({ lang, content, onClose }: { lang: UiLang; content?: string; onClose: () => void }) {
  const { t } = useLang();
  const [linkError, setLinkError] = useState(false);
  const [step, setStep] = useState(0);
  const article = useRef<HTMLElement>(null);
  const outline = useRef<HTMLElement>(null);
  useEffect(() => {
    outline.current?.querySelector("[aria-current]")?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
  }, [step]);
  const zh = lang === "zh";
  const blocks = useMemo(() => parseGuideMd(content ?? ""), [content]);
  const headings = blocks.flatMap(block =>
    block.kind === "heading" && block.level < 3
      ? [block.inline.map(token => token.kind === "image" ? token.alt : token.text).join("")]
      : []);
  const last = step === headings.length - 1;
  function jump(next: number) {
    setStep(next);
    article.current?.querySelectorAll<HTMLElement>("h2,h3")[next]?.scrollIntoView?.({ block: "start" });
  }
  if (!content) return <p className="qt-inline-error">{t("edit.guideDocMissing")}</p>;
  return <>
    <div className="qt-guide-columns">
      <nav ref={outline} aria-label={zh ? "目录" : "Contents"} className="qt-guide-outline">
        {headings.map((title, index) => <button type="button" key={index}
          aria-current={step === index ? "step" : undefined} onClick={() => jump(index)}>
          <span>{String(index + 1).padStart(2, "0")}</span>
          {index === 0 ? (zh ? "概览" : "Overview") : title}
        </button>)}
      </nav>
      <article ref={article} className="qt-guide-article" onScroll={event => {
        const box = event.currentTarget;
        const top = box.getBoundingClientRect().top + 24;
        let next = 0;
        box.querySelectorAll("h2,h3").forEach((h,i) => {
          if (h.getBoundingClientRect().top <= top) next = i;
        });
        if (box.scrollTop + box.clientHeight >= box.scrollHeight - 1) next = headings.length - 1;
        setStep(next);
      }}>
        <div className="qt-guide-content">
          {blocks.map((block, i) => <GuideBlockView key={i} block={block} onOpenLink={href => {
            setLinkError(false);
            api.openConsoleUrl(href).catch(() => setLinkError(true));
          }} />)}
        </div>
      </article>
    </div>
    {linkError && <p className="qt-inline-error" role="alert">{t("card.consoleOpenFailed")}</p>}
    <div className="qt-guide-actions">
      <Button icon={ArrowLeft} disabled={!step} onClick={() => jump(step - 1)}>{zh ? "上一节" : "Previous"}</Button>
      <span aria-live="polite">{step + 1} / {headings.length}</span>
      <Button variant="primary" onClick={() => last ? onClose() : jump(step + 1)}>
        {last ? (zh ? "完成" : "Done") : (zh ? "下一节" : "Next")}
        {last ? <Check size={16} aria-hidden="true" /> : <ArrowRight size={16} aria-hidden="true" />}
      </Button>
    </div>
  </>;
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
