import { createContext } from "react";

export interface HomeCardStatus {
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
