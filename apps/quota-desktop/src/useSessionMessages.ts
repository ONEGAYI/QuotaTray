// 桌面铃铛是 Rust 会话的视图；Android 仍接管前台事件和 Worker 移交。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { listen } from "@tauri-apps/api/event";
import { api, type BalanceNotice, type MessageCenterSnapshot } from "./api";
import {
  acceptBalanceNotices, mergeMessage, messageId, pruneRecovered, RECOVERED_TTL_MS,
  removeMessage, type CenterMessage,
} from "./components/messageCenterView";

function withMessages(prev: MessageCenterSnapshot, messages: CenterMessage[]): MessageCenterSnapshot {
  if (prev.messages === messages) return prev;
  const alive = new Set(messages.map(messageId));
  return { messages, seen: prev.seen.filter((id) => alive.has(id)) };
}

// 移交是后端读清操作。Promise 属于 WebView，而非某一次 effect；无人接收时先留在内存。
let foregroundRead: Promise<void> | undefined;
let receiver: ((items: BalanceNotice[]) => void) | undefined;
let unclaimed: BalanceNotice[] = [];

function consumeHandoff() {
  if (receiver && unclaimed.length) {
    const items = unclaimed;
    unclaimed = [];
    receiver(items);
  }
}

function mobileForeground(visible: boolean, enqueue: (items: BalanceNotice[]) => void) {
  receiver = visible ? enqueue : undefined;
  if (!visible) {
    foregroundRead = undefined; // 下一次真正回前台仍要通知 Worker，即使上次回执未到。
    return api.setAppForeground(false);
  }
  consumeHandoff();
  if (!foregroundRead) {
    const read = api.setAppForeground(true).then(items => {
      unclaimed.push(...items);
      consumeHandoff();
    }).finally(() => { if (foregroundRead === read) foregroundRead = undefined; });
    foregroundRead = read;
  }
  return foregroundRead;
}

export function useSessionMessages(backend: boolean) {
  const qc = useQueryClient();
  const [isPageVisible, setVisible] = useState(() => document.visibilityState === "visible");
  const [snapshot, setSnapshot] = useState<MessageCenterSnapshot>({ messages: [], seen: [] });
  const seen = useMemo(() => new Set(snapshot.seen), [snapshot.seen]);

  // 通知、初读和按钮回执都可能交错。只应用最后发起的读取/操作的快照。
  const latestRequest = useRef<symbol | null>(null);
  const sync = useCallback(async (read: () => Promise<MessageCenterSnapshot> = api.getMessageCenterState) => {
    const request = Symbol();
    latestRequest.current = request;
    try {
      const latest = await read();
      if (latestRequest.current === request) setSnapshot(latest);
    } catch (err) {
      console.error("同步会话消息中心失败：", err);
    }
  }, []);

  const newest = useRef(new Map<string, number>());
  const enqueue = useCallback((items: BalanceNotice[]) => {
    const fresh = acceptBalanceNotices(items, newest.current, Date.now());
    if (fresh.length) setSnapshot((prev) => fresh.reduce(
      (value, item) => withMessages(value, mergeMessage(value.messages, item)), prev,
    ));
  }, []);

  useEffect(() => {
    let active = true;
    if (backend) {
      // 先订阅再读：启动查询或下载在窗口挂载期间完成，也不会丢边沿。
      const stop = listen("message-center-changed", () => { if (active) void sync(); });
      void stop.then(() => { if (active) void sync(); }).catch((err) => console.error("消息中心监听失败：", err));
      return () => {
        active = false;
        latestRequest.current = null;
        void stop.then((off) => off(), () => {});
      };
    }
    const update = (message: CenterMessage) => {
      if (active) setSnapshot((prev) => withMessages(prev, mergeMessage(prev.messages, message)));
    };
    const stops = [
      listen<{ version: string }>("update-ready", ({ payload }) => update({ kind: "update-ready", version: payload.version })),
      listen<{ version: string }>("update-available", ({ payload }) => update({ kind: "update-available", version: payload.version })),
      ...(["low-balance", "balance-recovered"] as const).map((kind) =>
        listen<BalanceNotice>(kind, ({ payload }) => { if (active) enqueue([payload]); })),
    ];
    return () => { active = false; for (const stop of stops) void stop.then((off) => off()); };
  }, [backend, enqueue, sync]);

  useEffect(() => {
    const change = () => {
      const visible = document.visibilityState === "visible";
      setVisible(visible);
      const transfer = backend ? api.setAppForeground(visible) : mobileForeground(visible, enqueue);
      void transfer.catch(() => console.warn("同步前后台状态失败"));
      if (visible) void qc.invalidateQueries({ queryKey: ["notification-permission"] });
    };
    change();
    document.addEventListener("visibilitychange", change);
    return () => {
      if (!backend && receiver === enqueue) receiver = undefined;
      document.removeEventListener("visibilitychange", change);
    };
  }, [backend, enqueue, qc]);

  // 桌面查询成功时后端已清理恢复卡。若没有后续查询，可见窗口只在最近的 TTL 到点时补读。
  const expiresAt = backend ? Math.min(...snapshot.messages.map((m) =>
    m.kind === "balance-recovered" ? m.at + RECOVERED_TTL_MS : Infinity)) : Infinity;
  useEffect(() => {
    if (!isPageVisible || !Number.isFinite(expiresAt)) return;
    const timer = window.setTimeout(() => void sync(), Math.max(0, expiresAt - Date.now()));
    return () => window.clearTimeout(timer);
  }, [expiresAt, isPageVisible, sync]);

  const catchUp = useRef(false);
  useEffect(() => {
    if (backend) return;
    if (!isPageVisible) { catchUp.current = true; return; }
    const tick = async () => {
      try {
        const samples = await api.getSnapshots();
        const at = new Map(Object.entries(samples).map(([id, entry]) => [id, entry.at]));
        setSnapshot((prev) => withMessages(prev, pruneRecovered(prev.messages, new Set(prev.seen), at, Date.now())));
      } catch { /* 本轮快照不可用，等下次可见 tick。 */ }
    };
    if (catchUp.current) { catchUp.current = false; void tick(); }
    const timer = window.setInterval(tick, 60_000);
    return () => window.clearInterval(timer);
  }, [backend, isPageVisible]);

  const onMessagesSeen = () => {
    if (backend) void sync(api.markMessageCenterSeen);
    else setSnapshot((prev) => ({ ...prev, seen: prev.messages.map(messageId) }));
  };
  const dismissMessage = (id: string) => {
    if (backend) void sync(() => api.dismissMessageCenterItem(id));
    else setSnapshot((prev) => withMessages(prev, removeMessage(prev.messages, id)));
  };
  return { isPageVisible, messages: snapshot.messages, messageSeen: seen, onMessagesSeen, dismissMessage };
}
