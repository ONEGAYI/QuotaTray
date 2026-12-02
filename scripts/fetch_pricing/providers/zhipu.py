# -*- coding: utf-8 -*-
"""智谱国内站（docs.bigmodel.cn）定价抓取组件。

已实现
------
- CNY 按量价格矩阵：官方文档站定价页为 Mintlify SSG，页面地址加
  ``.md`` 即得 markdown 直出（curl 无需浏览器）。
- 解析「表头为 模型名称 / 上下文 / 输入单价 / 输出单价」的表格
  （最新模型、文本模型、视觉理解三张，含折叠区 ``> [accordion]``
  引用块内的表格）；搜索工具、多模态生成、语音、向量等表按表头
  形态排除。
- 分档计价（上下文列为「输入长度 [0, 32K)」等）每档独立成行：
  model_id 带档位后缀（如 "GLM-5-Turbo（输入长度 [0, 32K)）"），
  markdown 转义的 ``\\[`` 还原为 ``[``。
- 「免费」按 0.0 收录；三价不齐的行（缓存命中为「不支持」等）跳过
  收录，不猜测语义，宁缺毋错。
- 限时促销双价：单元格为 ``~~原价~~ 现价`` 时取现价、原价三档存
  promo_original（页面无促销徽标，promo 留空）。
- 同一型号跨表重复出现时首个出现者生效（最新模型表在前）。
- 智谱按量无峰谷：peak 与 off_peak 同价输出。

局限
----
- 仅 CNY；其他币种抛 SourceUnavailable（智谱开放平台按量计价币种单一）。
- 缓存存储列（限时免费）不计入三价，不解析。
- 2026-12-02 起弃用 open.bigmodel.cn/pricing 的 SPA 主 bundle：该版本
  主 bundle 已不含价格对象块（原 inPrice/outPrice/hit 锚点失效），
  文档站 markdown 是更稳定的确定性来源。表头改名或列序调整时模型表
  不再被识别（价格列出现未知文本则 ParseError），需对照 fixtures
  快照人工适配。
- GLM Coding Plan（订阅积分制）不在本组件范围：其倍率权益说明不是
  按量价格矩阵，仍在 catalog.json 人工维护。
"""

import re
from datetime import datetime, timezone

from ._http import http_get
from .model import (
    ModelPricing,
    ParseError,
    PricingSnapshot,
    SourceUnavailable,
    Tier,
)

PROVIDER_ID = "zhipu"
DISPLAY_NAME = "智谱 BigModel（国内站）"
DEFAULT_CURRENCY = "CNY"

PRICING_URL = "https://docs.bigmodel.cn/cn/guide/start/pricing"
# Mintlify 文档站：页面地址加 .md 即 markdown 直出
MARKDOWN_URL = PRICING_URL + ".md"

SOURCE_NOTE = (
    f"{PRICING_URL} 文档站 markdown 直出（.md），"
    "表头形态锚点解析（模型名称/上下文/输入单价/输出单价）"
)

# 按量模型表表头前四列；含「简介/规格/单价」的工具、生成、语音等表不匹配
_MODEL_TABLE_HEAD = (
    "模型名称",
    "上下文",
    "输入单价（元/百万 Tokens）",
    "输出单价（元/百万 Tokens）",
)
# 模型行必备列数：模型名称/上下文/输入单价/输出单价/缓存存储/缓存命中
# （最新模型表多一列「输入模态」，忽略）
_ROW_MIN_CELLS = 6
# 三价列位：键 → (列序号, 列名)
_PRICE_CELLS = {
    "miss": (2, "输入单价"),
    "out": (3, "输出单价"),
    "hit": (5, "缓存命中"),
}

_QUOTE_PREFIX_RE = re.compile(r"^(?:>\s?)+")
_SEPARATOR_CELL_RE = re.compile(r"^-+$")
_NUMBER_RE = re.compile(r"^\d+(?:\.\d+)?$")
# 促销双价：~~原价~~ 现价
_PROMO_RE = re.compile(r"^~~(\d+(?:\.\d+)?)~~\s*(\d+(?:\.\d+)?)$")
# 无此项计费的标记：三价不齐的行整体跳过
_NOT_APPLICABLE = ("不支持", "—", "-", "\\")
# 上下文列的分档计价写法：「输入长度 [0, 32K)」「输入 [0, 32K)，输出 …」
_TIERED_PREFIXES = ("输入", "输出")
# markdown 转义的方括号 \[ \]
_ESCAPE_RE = re.compile(r"\\([\[\]])")


def _split_row(line: str) -> list:
    """表格行 → 单元格列表（已剥去引用块前缀）；非表格行返回 []。"""
    text = _QUOTE_PREFIX_RE.sub("", line.strip()).strip()
    if not (text.startswith("|") and text.endswith("|")):
        return []
    return [cell.strip() for cell in text[1:-1].split("|")]


def _parse_price_cell(text: str, field: str) -> tuple:
    """价格单元格 → (现价, 原价或 None)。

    「免费」按 0.0 收录；~~原价~~ 现价 为促销双价；其余非数字文本
    （如价格列出现「限时免费」）视为结构变更，抛 ParseError。
    """
    if text == "免费":
        return 0.0, None
    m = _PROMO_RE.match(text)
    if m:
        return float(m.group(2)), float(m.group(1))
    if _NUMBER_RE.match(text):
        return float(text), None
    raise ParseError(
        f"不支持的价格值 {text!r}（字段 {field}，可能数据结构变更）"
    )


def parse_pricing_md(md_text: str) -> PricingSnapshot:
    """解析文档站定价页 markdown → PricingSnapshot。结构漂移抛 ParseError。"""
    models = []
    seen = set()
    in_model_table = False
    for line in md_text.splitlines():
        cells = _split_row(line)
        if not cells:
            in_model_table = False  # 空行或非表格行结束当前表
            continue
        if tuple(cells[:4]) == _MODEL_TABLE_HEAD:
            in_model_table = True
            continue
        if not in_model_table:
            continue
        if all(_SEPARATOR_CELL_RE.match(cell) for cell in cells):
            continue
        if len(cells) < _ROW_MIN_CELLS:
            raise ParseError(
                f"模型行单元格数 {len(cells)} < {_ROW_MIN_CELLS}"
                f"（表格结构可能已变更）：{cells!r}"
            )
        name, context = cells[0], cells[1]
        if not name:
            raise ParseError("模型行的模型名称为空（表格结构可能已变更）")

        # 三价不齐（任一列为「不支持」等）不收录：不猜测语义
        prices = {key: cells[idx] for key, (idx, _) in _PRICE_CELLS.items()}
        if any(text in _NOT_APPLICABLE for text in prices.values()):
            continue
        parsed = {
            key: _parse_price_cell(text, _PRICE_CELLS[key][1])
            for key, text in prices.items()
        }
        # 促销双价必须三价齐全，部分划线属结构歧义
        originals = {key: orig for key, (_, orig) in parsed.items() if orig is not None}
        if originals and len(originals) < len(parsed):
            raise ParseError(
                f"模型 {name} 促销双价不齐：{prices!r}（结构歧义，需人工确认）"
            )
        promo_original = (
            Tier(originals["hit"], originals["miss"], originals["out"])
            if originals
            else None
        )
        tier = Tier(parsed["hit"][0], parsed["miss"][0], parsed["out"][0])

        context = _ESCAPE_RE.sub(r"\1", context)
        model_id = (
            f"{name}（{context}）" if context.startswith(_TIERED_PREFIXES) else name
        )
        if model_id in seen:
            continue  # 跨表重复：首个出现者生效
        seen.add(model_id)
        models.append(
            ModelPricing(
                model_id=model_id,
                version=context,
                # 文档站无促销徽标：仅有划线原价时 promo 留空
                promo_original=promo_original,
                off_peak=tier,
                peak=tier,  # 无峰谷
            )
        )

    if not models:
        raise ParseError("未找到模型定价表（页面可能已改版）")
    return PricingSnapshot(
        provider=PROVIDER_ID,
        currency=DEFAULT_CURRENCY,
        source_url=PRICING_URL,
        fetched_at=datetime.now(timezone.utc).isoformat(timespec="seconds"),
        models=models,
    )


def fetch(currency: str = None) -> PricingSnapshot:
    """网络抓取入口：markdown 直出 → 解析。仅支持 CNY。"""
    if currency not in (None, DEFAULT_CURRENCY):
        raise SourceUnavailable(
            f"智谱国内站仅提供 CNY 计价，不支持 {currency}"
        )
    return parse_pricing_md(http_get(MARKDOWN_URL))
