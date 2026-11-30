import { describe, expect, it } from "vitest";
import {
  buildSnapshotWindowLabelMap,
  resolveHistoryWindowName,
  scopeName,
} from "./UsageStatsPage";

describe("使用统计的窗口显示名", () => {
  it("窗口键的全角/半角括号标注决定显示名", () => {
    expect(scopeName("OpenCode（5h）", 0, "zh")).toBe("5h");
    expect(scopeName("GLM Coding Plan（MCP）", 2, "en")).toBe("MCP");
  });

  it("week 与 month 标注按语言本地化，避免中英混杂", () => {
    expect(scopeName("Kimi Code（week）", 1, "zh")).toBe("周限");
    expect(scopeName("Kimi Code（week）", 1, "en")).toBe("Weekly");
    expect(scopeName("OpenCode（month）", 2, "zh")).toBe("月限");
    expect(scopeName("OpenCode（month）", 2, "en")).toBe("Monthly");
    expect(scopeName("Antigravity（Gemini · week）", 1, "zh")).toBe("Gemini · 周限");
    expect(scopeName("Antigravity（Claude / GPT · week）", 3, "en")).toBe("Claude / GPT · Weekly");
  });

  it("无括号的合成键回退序号，其余原样透出", () => {
    expect(scopeName("w1", 0, "zh")).toBe("窗口 1");
    expect(scopeName("w2#2", 1, "en")).toBe("Window 2");
    expect(scopeName("自定义窗口", 0, "zh")).toBe("自定义窗口");
  });

  it("Round 2 #10 & Round 6 L3：单一实时状态标签源直接映射展示池名，不依赖墙钟比较；无实时数据时回退 scopeName", () => {
    expect(scopeName("Antigravity::team-a-1234::week", 0, "zh")).toBe("team-a-1234 · 周限");
    expect(scopeName("Antigravity::team-a-1234::week", 0, "en")).toBe("team-a-1234 · Weekly");
    expect(scopeName("Antigravity::claude::5h", 0, "zh")).toBe("Claude / GPT · 5h");
    expect(scopeName("Antigravity::inferred-claude::5h", 0, "zh")).toBe("Claude / GPT · 5h");
    expect(scopeName("Antigravity::exp-gemini::week", 0, "en")).toBe("Gemini · Weekly");

    const labelMap = buildSnapshotWindowLabelMap({
      ag: {
        ok: true,
        at: 1000,
        error: null,
        data: [
          {
            plan_name: "Antigravity（Argon Pro · week）",
            used: 20,
            unit: "%",
            extra: {
              pool_id: "team-a-1234",
              pool_name: "Argon Pro",
              window: "weekly",
              window_key_contract: "quota-core/v1",
              window_key: "Antigravity::team-a-1234::week",
            },
          },
        ],
      },
    });
    expect(
      resolveHistoryWindowName("ag", "Antigravity::team-a-1234::week", 0, "zh", labelMap),
    ).toBe("Argon Pro · 周限");

    // Round 5/6 L2 & L3：含全角括号的池名直接消费结构化 pool_name+window；即使采样墙钟回拨仍取最新提交状态；非 quota-core/v1 契约忽略
    const rollbackAndBracketMap = buildSnapshotWindowLabelMap({
      ag: {
        ok: true,
        at: 500, // 模拟墙钟回拨到比先前更小的毫秒数
        error: null,
        data: [
          {
            plan_name: "Antigravity（Gemini（团队） · week）",
            used: 15,
            unit: "%",
            extra: {
              pool_id: "exp-team-fw",
              pool_name: "Gemini（团队）",
              window: "weekly",
              window_key_contract: "quota-core/v1",
              window_key: "Antigravity::exp-team-fw::week",
            },
          },
        ],
      },
      script1: {
        ok: true,
        at: 3000,
        error: null,
        data: [
          {
            plan_name: "weekly",
            used: 10,
            unit: "%",
            extra: { window_key: "Antigravity::exp-team-fw::week" },
          },
        ],
      },
    });
    expect(
      resolveHistoryWindowName("ag", "Antigravity::exp-team-fw::week", 0, "zh", rollbackAndBracketMap),
    ).toBe("Gemini（团队） · 周限");
    expect(
      resolveHistoryWindowName("ag", "Antigravity::exp-team-fw::week", 0, "en", rollbackAndBracketMap),
    ).toBe("Gemini（团队） · Weekly");
    expect(rollbackAndBracketMap.has("script1\0Antigravity::exp-team-fw::week")).toBe(false);
  });
});
