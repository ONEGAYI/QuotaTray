import { createContext } from "react";

/** 统计按历史窗口键和度量匹配；临时匿名窗口没有可追踪历史。 */
export interface TrendWindow {
  windowKey: string | null;
  metric: "percent" | "absolute";
}

export interface HomeCardStatus {
  trend?: TrendWindow;
  attention: boolean;
  busy: boolean;
  quick: string;
}

interface HomeContextValue {
  focus: string | null;
  onlyAttention: boolean;
  open: (id: string) => void;
  report: (id: string, status: HomeCardStatus | null) => void;
  refreshers: Map<string, () => Promise<unknown>>;
}

export const HomeContext = createContext<HomeContextValue | null>(null);
