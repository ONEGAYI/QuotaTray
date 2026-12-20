// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { api } from "../api";
import { LangProvider } from "../i18n";
import { WebDavSettings } from "./WebDavSettings";
import { DesktopQuotas } from "./DesktopQuotas";

vi.mock("../queries", () => ({
  useSettings: () => ({ data: { language: "zh" } }),
  useNativeMetas: () => ({ data: [{ id: "deepseek", name: "DeepSeek" }] }),
}));
vi.mock("../api", () => ({ api: {
  webdavStatus: vi.fn(), webdavConfigure: vi.fn(), webdavSync: vi.fn(), webdavDisable: vi.fn()
} }));
afterEach(() => { cleanup(); vi.resetAllMocks(); });
function show(node: React.ReactNode) {
  const client = new QueryClient();
  render(<QueryClientProvider client={client}><LangProvider>{node}</LangProvider></QueryClientProvider>);
}
it("快照区只有顶部向下滑过阈值才刷新，缓存保留且标明只读", async () => {
  vi.mocked(api.webdavStatus).mockResolvedValue({enabled:true, rows:[], error:null});
  vi.mocked(api.webdavSync).mockResolvedValue({enabled:true, rows:[], error:null});
  show(<div className="qt-main-content"><DesktopQuotas /></div>);
  const status = await screen.findByText("只读");
  const zone = status.closest("section")!;
  const scroller = zone.parentElement!;
  await waitFor(() => expect(api.webdavSync).toHaveBeenCalledTimes(1));
  await waitFor(() => expect(screen.getByRole("button",{name:"刷新快照"}).hasAttribute("disabled")).toBe(false));
  function pull(dy: number) {
    const point = (y: number) => ({identifier:1, clientY:y, clientX:20});
    fireEvent.touchStart(zone,{touches:[point(40)]});
    fireEvent.touchMove(zone,{touches:[point(40+dy)]});
    fireEvent.touchEnd(zone,{touches:[],changedTouches:[point(40+dy)]});
  }
  scroller.scrollTop=110; pull(86);
  scroller.scrollTop=0; pull(12);
  expect(api.webdavSync).toHaveBeenCalledTimes(1);
  pull(86);
  await waitFor(() => expect(api.webdavSync).toHaveBeenCalledTimes(2));
});

const off = { enabled: false, rows: [], error: null };
it("手机启动、手动刷新与回前台失败后保留各窗口和原查询时刻，错误不原样回显", async () => {
  const cached = { enabled: true, rows: [{ provider:"codex", at: 1700000000000, windows: [
    {label:"5h", remaining:42, reset_at:1700001000000}, {label:"week",remaining:17.5,reset_at:null}
  ] }], error: null };
  vi.mocked(api.webdavStatus).mockResolvedValue(cached);
  vi.mocked(api.webdavSync).mockRejectedValue("sensitive raw error");
  show(<DesktopQuotas />);
  expect(await screen.findByText("42%")).toBeTruthy();
  expect(screen.getByText("17.5%")).toBeTruthy();
  await waitFor(() => expect(api.webdavSync).toHaveBeenCalledTimes(1));
  fireEvent.click(screen.getByRole("button", {name:"刷新快照"}));
  await waitFor(() => expect(api.webdavSync).toHaveBeenCalledTimes(2));
  await waitFor(() => expect(screen.getByRole("button", {name:"刷新快照"}).hasAttribute("disabled")).toBe(false));
  expect(screen.getByText(/仍显示上次成功的快照/)).toBeTruthy();
  fireEvent(document, new Event("visibilitychange"));
  await waitFor(() => expect(api.webdavSync).toHaveBeenCalledTimes(3));
  expect(screen.getByText(/电脑查询.*2023/)).toBeTruthy();
  expect(screen.getByText(/重置.*2023/)).toBeTruthy();
  expect(screen.queryByText(/sensitive/)).toBeNull();
});
it.each([false, true])("已配对管理页显示实际快照和查询时间，手动操作成功/失败不混淆 mobile=%s", async mobile => {
  const window = { label:"5h", remaining:42, reset_at:null };
  const active = { enabled:true, error:null, rows:[
    { provider:"codex", at:1700000000000, windows:[window, window] },
    { provider:"claude", name:"研发订阅", at:1735689600000, windows:[window] },
  ] };
  vi.mocked(api.webdavStatus).mockResolvedValue(active);
  vi.mocked(api.webdavSync).mockResolvedValueOnce(active).mockRejectedValueOnce({http:{ step:"read",status:403 }});
  show(<WebDavSettings mobile={mobile} />);
  fireEvent.click(await screen.findByText("管理同步"));
  expect(screen.getByText(mobile ? "WebDAV → 手机" : "电脑 → WebDAV")).toBeTruthy();
  expect(screen.getByText("Codex")).toBeTruthy();
  expect(screen.getByText("研发订阅").closest("li")).toBeTruthy();
  expect(screen.getByText("2 个窗口")).toBeTruthy();
  expect(screen.getByText(/2023/).closest("li")?.textContent).toContain("Codex");
  expect(screen.getByText("停用同步").closest("footer")).toBeTruthy();
  const action = screen.getByText(mobile ? "刷新快照" : "立即上传");
  const done = mobile ? "已读取快照" : "上传完成";
  expect(screen.queryByText(done)).toBeNull();
  fireEvent.click(action);
  expect(await screen.findByText(done)).toBeTruthy();
  fireEvent.click(action);
  expect((await screen.findByRole("alert")).textContent).toContain("HTTP 403");
  expect(screen.queryByText(done)).toBeNull();
  expect(screen.getByText("Codex")).toBeTruthy();
  fireEvent.click(screen.getByText("重新配对"));
  fireEvent.click(screen.getByText("取消"));
  expect(screen.getByText("Codex")).toBeTruthy();
  expect(api.webdavDisable).not.toHaveBeenCalled();
});

it("账户页自动拉取失败后，从管理同步重试成功立即清除旧警告", async () => {
  const cached = { enabled: true, error: null, rows: [
    { provider: "codex", at: 123, windows: [{ label: "week", remaining: 17, reset_at: null }] },
  ] };
  const fresh = { ...cached, rows: [{ ...cached.rows[0], at: 456,
    windows: [{ label: "week", remaining: 91, reset_at: null }] }] };
  vi.mocked(api.webdavStatus).mockResolvedValue(cached);
  vi.mocked(api.webdavSync).mockRejectedValueOnce("network").mockResolvedValueOnce(fresh);
  show(<><DesktopQuotas /><WebDavSettings mobile /></>);
  expect(await screen.findByText(/仍显示上次成功的快照/)).toBeTruthy();
  fireEvent.click(screen.getByText("管理同步"));
  fireEvent.click(screen.getByText("刷新快照"));
  expect(await screen.findByText("91%")).toBeTruthy();
  expect(screen.queryByText(/仍显示上次成功的快照/)).toBeNull();
});

it("手机区分余额、用量、百分比与同类自定义查询", async () => {
  const window = {label:"", reset_at:null};
  const view = {enabled:true, error:null, rows:[
    {provider:"deepseek",at:1700000000000,windows:[{...window,remaining:15.23,unit:"CNY"},{...window,remaining:-3.25,unit:"USD"}]},
    {provider:"template",at:1700000000000,windows:[{...window,remaining:8,unit:"credits",total:10,used:2}]},
    {provider:"script",at:1700000000000,windows:[{...window,remaining:null,unit:"",used:36}]},
    {provider:"script",at:1700000000000,windows:[{...window,remaining:17.5,unit:"%"}]},
  ]};
  vi.mocked(api.webdavStatus).mockResolvedValue(view);
  vi.mocked(api.webdavSync).mockResolvedValue(view);
  show(<DesktopQuotas />);
  expect(await screen.findByText("DeepSeek")).toBeTruthy();
  expect(screen.getByText("15.23 CNY")).toBeTruthy();
  expect(screen.getByText("-3.25 USD")).toBeTruthy();
  expect(screen.getByText("8 credits")).toBeTruthy();
  expect(screen.getByText("脚本 #1")).toBeTruthy();
  expect(screen.getByText("脚本 #2")).toBeTruthy();
  expect(screen.getByText("36").parentElement?.textContent).toContain("已用");
  expect(screen.getByText("17.5%")).toBeTruthy();
});

it("手机按电脑条目名显示预置、模板和同类型脚本，旧快照才回退编号", async () => {
  const sample = { at: 123, windows: [{ label: "week", remaining: 72, reset_at: null }] };
  const view = { enabled: true, error: null, rows: [
    { ...sample, provider: "codex", name: "工作账号" },
    { ...sample, provider: "template", name: "家庭中转" },
    { ...sample, provider: "script", name: "API <A> & B" },
    { ...sample, provider: "script", name: "实验资源" },
  ] };
  vi.mocked(api.webdavStatus).mockResolvedValue(view);
  vi.mocked(api.webdavSync).mockResolvedValue(view);
  show(<DesktopQuotas />);
  await screen.findByRole("heading", { name: "工作账号" });
  for (const row of view.rows) expect(screen.getByRole("heading", { name: row.name })).toBeTruthy();
  expect(screen.queryByText(/脚本 #/)).toBeNull();
  expect(screen.queryByRole("tablist")).toBeNull();
});

it("AGY 每池同时展示 5 小时和周额度，重置时刻逐窗绑定", async () => {
  const at = 1700000000000;
  const view = { enabled: true, error: null, rows: [{ provider: "antigravity", at, windows: [
    { label: "Gemini · 5h", remaining: 76, reset_at: at + 1000 },
    { label: "Gemini · week", remaining: 43, reset_at: at + 9000 },
    { label: "#1 · week", remaining: 0, reset_at: null },
  ] }] };
  vi.mocked(api.webdavStatus).mockResolvedValue(view);
  vi.mocked(api.webdavSync).mockResolvedValue(view);
  show(<DesktopQuotas />);
  const tabs = within(await screen.findByRole("tablist", { name: "模型额度池" }));
  const gemini = tabs.getByRole("tab", { name: "Gemini", selected: true });
  const other = tabs.getByRole("tab", { name: "额度池 1", selected: false });
  const group = within(screen.getByRole("tabpanel", { name: "Gemini" }));
  for (const [name, percent, reset] of [["5 小时额度", 76, at + 1000], ["每周额度", 43, at + 9000]] as const) {
    const row = within(group.getByRole("group", { name }));
    expect(row.getByRole("meter").getAttribute("aria-valuenow")).toBe(String(percent));
    expect(row.getByText(/重置/).getAttribute("datetime")).toBe(new Date(reset).toISOString());
  }
  expect(screen.queryByText("0%")).toBeNull();
  fireEvent.click(other);
  expect(within(screen.getByRole("tabpanel", { name: "额度池 1" })).getByText("0%")).toBeTruthy();
  expect(screen.queryByText("76%")).toBeNull();
  fireEvent.keyDown(other, { key: "ArrowLeft" });
  expect(document.activeElement).toBe(gemini);
  expect(screen.getAllByRole("meter")).toHaveLength(2);
});

it("AGY 多账户单独选池，快照换序不串号，池消失时回到剩下的窗口", async () => {
  const windows = [
    { label: "Gemini · week", remaining: 42, reset_at: null },
    { label: "Claude / GPT · 5h", remaining: 31, reset_at: null },
  ];
  const a = { provider: "antigravity", at: 120, name: "甲", slot: "a", windows };
  const b = { ...a, name: "乙", slot: "b" };
  const view = { enabled: true, error: null, rows: [a, b] };
  vi.mocked(api.webdavStatus).mockResolvedValue(view);
  vi.mocked(api.webdavSync).mockResolvedValue(view);
  show(<DesktopQuotas />);
  await screen.findByText("甲");
  await waitFor(() => expect(screen.getByRole("button", { name: "刷新快照" }).hasAttribute("disabled")).toBe(false));
  const card = (name: string) => within(screen.getByText(name).closest("article")!);
  fireEvent.click(card("甲").getByRole("tab", { name: "Claude / GPT" }));
  expect(card("乙").getByText("42%")).toBeTruthy();
  vi.mocked(api.webdavStatus).mockResolvedValue({ ...view, rows: [b, { ...a, name: "新甲" }] });
  fireEvent.click(screen.getByRole("button", { name: "刷新快照" }));
  await screen.findByText("新甲");
  expect(card("新甲").getByText("31%")).toBeTruthy();
  expect(card("乙").getByText("42%")).toBeTruthy();
  vi.mocked(api.webdavStatus).mockResolvedValue({ ...view, rows: [{ ...a, windows: windows.slice(0, 1) }] });
  fireEvent.click(screen.getByRole("button", { name: "刷新快照" }));
  await screen.findByText("甲");
  expect(screen.queryByRole("tablist")).toBeNull();
  expect(screen.getByText("42%")).toBeTruthy();
});

it("自定义窗口无名称时按位置编号，没有分母不造占比，已用和总额与主读数分行", async () => {
  const base = { label: "", reset_at: null, unit: "credits" };
  const view = { enabled: true, error: null, rows: [
    { provider: "template", at: 123, windows: [{ ...base, remaining: 8, used: 2, total: 10 }, { ...base, remaining: -1 }] },
    { provider: "script", at: 123, windows: [{ ...base, remaining: null, used: 7 }] },
  ] };
  vi.mocked(api.webdavStatus).mockResolvedValue(view);
  vi.mocked(api.webdavSync).mockResolvedValue(view);
  show(<DesktopQuotas />);
  const first = within(await screen.findByRole("group", { name: "窗口 1" }));
  expect(first.getByRole("meter").getAttribute("aria-valuenow")).toBe("80");
  expect(first.getByText("8 credits").parentElement?.textContent).not.toContain("总额");
  expect(first.getByText(/已用 2.*总额 10 credits/)).toBeTruthy();
  expect(within(screen.getByRole("group", { name: "窗口 2" })).getByText("-1 credits")).toBeTruthy();
  expect(screen.getByText("7 credits").parentElement?.textContent).toContain("已用");
  expect(screen.getAllByRole("meter")).toHaveLength(1);
});

it("设置进入指引返回、预设只读测试、启用及停用", async () => {
  vi.mocked(api.webdavStatus).mockResolvedValue(off);
  vi.mocked(api.webdavConfigure)
    .mockRejectedValueOnce({http:{step:"base",status:405,detail:"untrusted text"}})
    .mockRejectedValueOnce({http:{step:"base",status:302}})
    .mockResolvedValueOnce(off).mockResolvedValueOnce({...off,enabled:true});
  vi.mocked(api.webdavDisable).mockResolvedValue();
  show(<WebDavSettings mobile={false} />);
  await waitFor(() => expect(screen.getByText("配置同步").hasAttribute("disabled")).toBe(false));
  fireEvent.click(screen.getByText("配置同步"));
  fireEvent.change(screen.getByLabelText("存储服务"), {target:{value:"other"}});
  expect(screen.getByLabelText("已有目录的 HTTPS 地址")).toBeTruthy();
  fireEvent.change(screen.getByLabelText("存储服务"), {target:{value:"nut"}});
  fireEvent.click(screen.getByText("坚果云配置指引"));
  expect(await screen.findByText("用坚果云同步电脑额度")).toBeTruthy();
  for (const name of [/Windows 客户端的第三方应用管理/, /添加应用密码按钮/]) {
    expect(screen.getByRole("button", { name }).querySelector("img")?.getAttribute("src")).toBeTruthy();
  }
  const image = screen.getByRole("button", { name: /坚果云网页的客户端提示/ });
  expect(image.getAttribute("aria-expanded")).toBe("false");
  fireEvent.click(image);
  expect(image.getAttribute("aria-expanded")).toBe("true");
  fireEvent.click(image);
  fireEvent.keyDown(document, {key:"Escape"});
  await waitFor(() => expect(screen.queryByText("用坚果云同步电脑额度")).toBeNull());
  for (const field of ["WebDAV 账号","应用密码","同步口令"]) {
    const input=screen.getByLabelText(field);
    if (field !== "WebDAV 账号") expect(input.getAttribute("type")).toBe("password");
    fireEvent.change(input,{target:{value:crypto.randomUUID()}});
  }
  fireEvent.click(screen.getByText("验证连接"));
  await waitFor(() => expect(api.webdavConfigure).toHaveBeenCalledWith(expect.objectContaining({base:"https://dav.jianguoyun.com/dav/"}),true));
  const reason=await screen.findByRole("alert");
  expect(reason.textContent).toMatch(/验证目录.*PROPFIND.*HTTP 405/);
  expect(reason.textContent).not.toMatch(/重定向|untrusted/);
  fireEvent.click(screen.getByText("验证连接"));
  expect((await screen.findByRole("alert")).textContent).toMatch(/HTTP 302.*重定向/);
  fireEvent.click(screen.getByText("验证连接"));
  expect((await screen.findByRole("status")).textContent).toContain("未验证");
  fireEvent.click(screen.getByText("启用上传"));
  fireEvent.click(await screen.findByText("停用同步"));
  fireEvent.click(await screen.findByText("确认停用"));
  await waitFor(() => expect(api.webdavDisable).toHaveBeenCalled());
  expect(api.webdavConfigure).toHaveBeenCalledTimes(4);
});
