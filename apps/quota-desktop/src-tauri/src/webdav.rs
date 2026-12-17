//! 桌面单写、Android 只读。设备文件与云端内容使用不同的密钥和类型。
//! 仅将电脑条目名称和窗口投影放入加密信封；不上传账户 ID、extra 或错误。
use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use base64::{Engine, engine::general_purpose::STANDARD};
#[cfg(any(desktop, test))]
use quota_core::UsageData;
use quota_core::Vault;
use reqwest::{Client, Method, Request, header};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::{path::Path, time::Duration};
use url::Url;
use zeroize::{Zeroize, Zeroizing};

const LIMIT: usize = 256 * 1024;
const MAX_DATE_MS: i64 = 8_640_000_000_000_000;
const MAGIC: &[u8] = b"QuotaTray:quota:v1:";
const FOLDER: &str = "QuotaTray/";
const FILE: &str = "QuotaTray/quota-v1.bin";
const LOCAL: &str = "QuotaTray:webdav:local:v1";

#[derive(Debug, Serialize, Copy, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Step {
    Base,
    Folder,
    Read,
    Create,
    Upload,
}

#[derive(Debug, Serialize, Copy, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Fault {
    Address,
    Credentials,
    Network,
    Http {
        step: Step,
        status: u16,
        #[serde(skip_serializing_if = "Option::is_none")]
        property: Option<u16>,
    },
    Connection {
        step: Step,
    },
    Invalid,
    Older,
    Local,
    Missing,
    NoSamples,
    Changed,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Pair {
    base: String,
    user: String,
    password: String,
    secret: String,
}

impl Drop for Pair {
    fn drop(&mut self) {
        self.password.zeroize();
        self.secret.zeroize();
        self.user.zeroize();
    }
}

fn endpoint(raw: &str) -> Result<Url, Fault> {
    if !raw.starts_with("https://")
        || raw.len() > 2048
        || raw.contains(['\\', '?', '#', '@'])
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
        || raw.split('/').any(|s| matches!(s, "." | ".."))
        || ["%2e", "%2f", "%5c"]
            .iter()
            .any(|p| raw.to_ascii_lowercase().contains(p))
    {
        return Err(Fault::Address);
    }
    let mut url = Url::parse(raw).map_err(|_| Fault::Address)?;
    if url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || raw.starts_with("https:///")
    {
        return Err(Fault::Address);
    }
    if !url.path().ends_with('/') {
        url.path_segments_mut()
            .map_err(|_| Fault::Address)?
            .push("");
    }
    Ok(url)
}

impl Pair {
    fn validate(&self) -> Result<Url, Fault> {
        if self.user.trim().is_empty()
            || self.user.contains(':')
            || self.password.trim().is_empty()
            || self.secret.trim().chars().count() < 16
            || self.password == self.secret
            || [&self.user, &self.password, &self.secret]
                .iter()
                .any(|s| s.len() > 1024 || s.chars().any(char::is_control))
        {
            return Err(Fault::Credentials);
        }
        endpoint(&self.base)
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
struct Window {
    label: String,
    remaining: Option<f64>,
    // 旧版只同步百分比；新的无单位计数显式写空串，不能将金额误读成百分比。
    #[serde(default = "percent_unit")]
    unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    used: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    total: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    valid: Option<bool>,
    reset_at: Option<i64>,
}
#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
struct Row {
    provider: String,
    // 仅使用本机配置中的显示名。旧快照缺省，不能用服务端返回的自由文本填补。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    slot: Option<String>,
    at: u64,
    windows: Vec<Window>,
}
#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    published: u64,
    rows: Vec<Row>,
}

fn percent_unit() -> String {
    "%".into()
}

fn known_source(provider: &str) -> bool {
    matches!(provider, "template" | "script") || quota_core::provider::find(provider).is_some()
}

// 脚本和模板中的 unit、plan_name 都可能直接取自响应。只放行额度单位和已知窗口，
// 保留未知单位的数值，而不是把账号、URL 或密钥混进同步文件。
fn safe_unit(value: &str) -> &str {
    match value.trim() {
        u @ ("%" | "CNY" | "USD" | "EUR" | "GBP" | "JPY" | "HKD" | "TWD" | "CAD" | "AUD"
        | "SGD" | "KRW" | "INR" | "RUB" | "BRL" | "CHF" | "RMB" | "USDT" | "USDC" | "¥"
        | "$" | "€" | "元" | "美元" | "人民币" | "次" | "点" | "积分" | "点数" | "额度"
        | "个" | "条" | "请求" | "次/天" | "次/月" | "tokens" | "token" | "Token"
        | "Tokens" | "credits" | "credit" | "Credits" | "requests" | "calls" | "points"
        | "units" | "GB" | "MB" | "GiB" | "MiB" | "B" | "KB" | "分钟" | "小时" | "seconds"
        | "minutes") => u,
        _ => "",
    }
}

// 平台有些窗口名称来自服务端，绝不透传任意字符串。未知窗口由客户端按位置编号。
#[cfg(any(desktop, test))]
fn label<'a>(provider: &str, data: &'a UsageData, unnamed: &mut HashMap<&'a str, usize>) -> String {
    let name = data.plan_name.as_deref().unwrap_or_default().trim();
    let inner = name
        .split_once('（')
        .and_then(|(_, s)| s.strip_suffix('）'))
        .unwrap_or(name);
    let (pool, period) = inner.rsplit_once(" · ").unwrap_or(("", inner));
    // 兼容脚本示例直接返回的周期名；仍只同步白名单内的固定词。
    let period = match period {
        "five_hour" => "5h",
        "weekly" => "week",
        "monthly" => "month",
        s => s,
    };
    let known = matches!(
        period,
        "week"
            | "week·Opus"
            | "week·Sonnet"
            | "Pro"
            | "Flash"
            | "Flash Lite"
            | "daily"
            | "MCP"
            | "month"
    ) || (period.len() <= 6
        && period
            .strip_suffix(['m', 'h', 'd', 's'])
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit())));
    if !known {
        return String::new();
    }
    if matches!(
        pool,
        "Claude / GPT"
            | "Claude"
            | "Gemini"
            | "Gemini Pro"
            | "Gemini Flash"
            | "GPT"
            | "Other"
            | "G3 Pro"
            | "G3 Flash"
    ) {
        return format!("{pool} · {period}");
    }
    // AGY 可同时返回多个非标准池。用本次查询内的序号关联同一池的各周期；
    // 不上传标识、工作区名，也不把序号当作跨次查询的稳定身份。
    if provider == "antigravity"
        && let Some(id) = data
            .extra
            .as_ref()
            .and_then(|e| e["pool_id"].as_str())
            .filter(|s| !s.is_empty())
    {
        let next = unnamed.len() + 1;
        let index = unnamed.entry(id).or_insert(next);
        return format!("#{index} · {period}");
    }
    period.into()
}

#[cfg(any(desktop, test))]
fn project(provider: &str, at: u64, data: &[UsageData]) -> Option<Row> {
    if !known_source(provider) || at == 0 {
        return None;
    }
    let mut unnamed = HashMap::new();
    let windows: Vec<_> = data
        .iter()
        .filter_map(|d| {
            let unit = safe_unit(d.unit.as_deref().unwrap_or_default());
            let percent = unit == "%";
            let numeric = |v: Option<f64>| v.filter(|n| n.is_finite());
            let total = numeric(d.total);
            let used = numeric(d.used);
            let remaining = if percent {
                quota_core::remaining_percent(d).map(|v| v.clamp(0., 100.))
            } else {
                numeric(d.remaining).or_else(|| numeric(Some(total? - used?)))
            };
            // 先按实际传输字段判空。脚本可能给出无效时间或仅有百分比总量，
            // 不能让一个空窗口导致整份快照无法通过接收端校验。
            let reset_at = d.reset_at.filter(|t| (1..=MAX_DATE_MS).contains(t));
            let (total, used) = if percent { (None, None) } else { (total, used) };
            if remaining.is_none()
                && total.is_none()
                && used.is_none()
                && d.is_valid.is_none()
                && reset_at.is_none()
            {
                return None;
            }
            Some(Window {
                label: label(provider, d, &mut unnamed),
                remaining,
                unit: unit.into(),
                total,
                used,
                valid: d.is_valid,
                reset_at,
            })
        })
        .collect();
    (!windows.is_empty()).then(|| Row {
        provider: provider.into(),
        name: None,
        slot: None,
        at,
        windows,
    })
}

fn accept(old: Option<&Snapshot>, s: &Snapshot) -> Result<(), Fault> {
    if s.rows.is_empty()
        || s.published > crate::state::now_ms() + 300_000
        || s.rows.iter().any(|r| {
            !known_source(&r.provider)
                || r.slot
                    .as_ref()
                    .is_some_and(|s| uuid::Uuid::parse_str(s).is_err())
                || r.at == 0
                || r.at > s.published
                || r.windows.is_empty()
                || r.windows.iter().any(|w| {
                    safe_unit(&w.unit) != w.unit
                        || (w.unit == "%"
                            && w.remaining.is_some_and(|v| !(0.0..=100.0).contains(&v)))
                        || (w.remaining.is_none()
                            && w.total.is_none()
                            && w.used.is_none()
                            && w.valid.is_none()
                            && w.reset_at.is_none())
                        || w.label.len() > 80
                        || w.reset_at.is_some_and(|t| !(1..=MAX_DATE_MS).contains(&t))
                })
        })
    {
        return Err(Fault::Invalid);
    }
    // 不能让重新上传的旧缓存仅靠更晚的发布时间抢占最近一次成功查询。
    if old.is_some_and(|v| {
        v.published > s.published
            || (v.published == s.published && v != s)
            || v.rows.iter().any(|prior| {
                s.rows
                    .iter()
                    .filter(|r| {
                        r.provider == prior.provider
                            && (prior.slot.is_none() || r.slot == prior.slot)
                    })
                    .map(|r| r.at)
                    .max()
                    .is_some_and(|at| at < prior.at)
            })
    }) {
        return Err(Fault::Older);
    }
    Ok(())
}

// v1 = magic || 随机 32B 盐 || 12B nonce || AES-256-GCM 密文及标签。
// Argon2id 参数由 v1 格式固定为 RustCrypto argon2 0.5 默认档，不接受远端指定的工作量。
fn cipher(secret: &str, salt: &[u8]) -> Result<Aes256Gcm, Fault> {
    let mut key = Zeroizing::new([0u8; 32]);
    argon2::Argon2::default()
        .hash_password_into(secret.as_bytes(), salt, key.as_mut())
        .map_err(|_| Fault::Invalid)?;
    Aes256Gcm::new_from_slice(key.as_ref()).map_err(|_| Fault::Invalid)
}

fn seal(secret: &str, s: &Snapshot) -> Result<Vec<u8>, Fault> {
    accept(None, s)?;
    let content = serde_json::to_vec(s).map_err(|_| Fault::Invalid)?;
    if content.len() + MAGIC.len() + 44 + 16 > LIMIT {
        return Err(Fault::Invalid);
    }
    let mut random = [0; 44];
    getrandom::fill(&mut random).map_err(|_| Fault::Local)?;
    let (salt, nonce) = random.split_at(32);
    let sealed = cipher(secret, salt)?
        .encrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: &content,
                aad: MAGIC,
            },
        )
        .map_err(|_| Fault::Invalid)?;
    Ok([MAGIC, &random, &sealed].concat())
}
fn open(secret: &str, bytes: &[u8]) -> Result<Snapshot, Fault> {
    if bytes.len() > LIMIT || bytes.len() < MAGIC.len() + 60 || !bytes.starts_with(MAGIC) {
        return Err(Fault::Invalid);
    }
    let (salt, tail) = bytes[MAGIC.len()..].split_at(32);
    let (nonce, ct) = tail.split_at(12);
    let raw = cipher(secret, salt)?
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: ct,
                aad: MAGIC,
            },
        )
        .map_err(|_| Fault::Invalid)?;
    let s = serde_json::from_slice(&raw).map_err(|_| Fault::Invalid)?;
    accept(None, &s)?;
    Ok(s)
}

#[derive(Serialize, Deserialize)]
struct Record {
    pair: Pair,
    // 仅在本机保险库密文中维护真实 ID → 随机匿名槽；重排同平台账户不串新鲜度。
    #[serde(default)]
    slots: HashMap<String, String>,
    snapshot: Option<Snapshot>,
}
#[derive(Serialize, Default)]
pub struct View {
    enabled: bool,
    rows: Vec<Row>,
    error: Option<Fault>,
}
impl Record {
    fn view(&self) -> View {
        View {
            enabled: true,
            rows: self
                .snapshot
                .as_ref()
                .map(|s| s.rows.clone())
                .unwrap_or_default(),
            error: None,
        }
    }
}
fn save(path: &Path, vault: &Vault, record: &Record) -> Result<(), Fault> {
    let text = Zeroizing::new(serde_json::to_string(record).map_err(|_| Fault::Local)?);
    let sealed = vault.encrypt(&text, LOCAL).map_err(|_| Fault::Local)?;
    quota_core::update::write_atomic_bytes(path, sealed.as_bytes()).map_err(|_| Fault::Local)
}
fn load(path: &Path, vault: &Vault) -> Result<Option<Record>, Fault> {
    let bytes = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Fault::Local),
    };
    let text = Zeroizing::new(vault.decrypt(&bytes, LOCAL).map_err(|_| Fault::Local)?);
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|_| Fault::Local)
}

struct Reply {
    status: u16,
    body: Vec<u8>,
    etag: Option<header::HeaderValue>,
}
#[async_trait::async_trait]
trait Transport: Sync {
    async fn send(&self, request: Request) -> Result<Reply, Fault>;
}
#[async_trait::async_trait]
impl Transport for Client {
    async fn send(&self, request: Request) -> Result<Reply, Fault> {
        let read = request.method() == Method::GET;
        let propfind = request.method().as_str() == "PROPFIND";
        let mut response = self.execute(request).await.map_err(|_| Fault::Network)?;
        let status = response.status().as_u16();
        let mut body = Vec::new();
        if (read && status == 200) || (propfind && status == 207) {
            while let Some(chunk) = response.chunk().await.map_err(|_| Fault::Network)? {
                if body.len() + chunk.len() > LIMIT {
                    return Err(Fault::Invalid);
                }
                body.extend_from_slice(&chunk);
            }
        }
        let etag = response.headers().get(header::ETAG).cloned();
        Ok(Reply { status, body, etag })
    }
}

// 只解析 resourcetype 所在的 propstat，不把 207 外壳或登录页当作授权成功。
// 不保存 href、响应正文、跳转目标或 XML 错误文本。
#[derive(Deserialize)]
enum DavDocument {
    #[serde(rename = "multistatus")]
    Multi { response: DavResponse },
}
#[derive(Deserialize)]
struct DavResponse {
    #[serde(default)]
    propstat: Vec<PropStat>,
    status: Option<String>,
}
#[derive(Deserialize)]
struct PropStat {
    prop: Option<Properties>,
    status: String,
}
#[derive(Deserialize)]
struct Properties {
    resourcetype: Option<ResourceType>,
}
#[derive(Deserialize)]
struct ResourceType {
    collection: Option<()>,
}

fn status_code(line: &str) -> Option<u16> {
    let mut parts = line.split_ascii_whitespace();
    if !parts.next()?.starts_with("HTTP/") {
        return None;
    }
    parts
        .next()?
        .parse()
        .ok()
        .filter(|s| (100..600).contains(s))
}

fn check_collection(step: Step, reply: Reply) -> Result<(), Fault> {
    let failed = |property| Fault::Http {
        step,
        status: reply.status,
        property,
    };
    if reply.status != 207 {
        return Err(failed(None));
    }
    let DavDocument::Multi { response } =
        quick_xml::de::from_reader(reply.body.as_slice()).map_err(|_| failed(None))?;
    if let Some(line) = response.status {
        return Err(failed(status_code(&line)));
    }
    let mut denied = None;
    for stat in response.propstat {
        let code = status_code(&stat.status);
        if code != Some(200) {
            denied = code;
        } else if stat
            .prop
            .and_then(|p| p.resourcetype)
            .and_then(|r| r.collection)
            .is_some()
        {
            return Ok(());
        }
    }
    Err(failed(denied))
}

impl Step {
    fn request(
        self,
        p: &Pair,
        base: &Url,
        body: Option<Vec<u8>>,
        condition: Option<(header::HeaderName, header::HeaderValue)>,
    ) -> Result<Request, Fault> {
        let (method, path) = match self {
            Self::Base => ("PROPFIND", ""),
            Self::Folder => ("PROPFIND", FOLDER),
            Self::Read => ("GET", FILE),
            Self::Create => ("MKCOL", FOLDER),
            Self::Upload => ("PUT", FILE),
        };
        let url = base.join(path).map_err(|_| Fault::Address)?;
        let method = Method::from_bytes(method.as_bytes()).map_err(|_| Fault::Address)?;
        let mut req = Request::new(method, url);
        let credentials = Zeroizing::new(format!("{}:{}", p.user, p.password));
        let auth = Zeroizing::new(format!("Basic {}", STANDARD.encode(credentials.as_bytes())));
        let mut header = header::HeaderValue::from_str(&auth).map_err(|_| Fault::Credentials)?;
        header.set_sensitive(true);
        req.headers_mut().insert(header::AUTHORIZATION, header);
        req.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-cache"),
        );
        if matches!(self, Step::Base | Step::Folder) {
            req.headers_mut()
                .insert("depth", header::HeaderValue::from_static("0"));
            req.headers_mut().insert(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("application/xml; charset=utf-8"),
            );
            *req.body_mut() = Some(
                r#"<d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/></d:prop></d:propfind>"#
                    .into(),
            );
        }
        if let Some((name, value)) = condition {
            req.headers_mut().insert(name, value);
        }
        if let Some(bytes) = body {
            req.headers_mut().insert(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("application/octet-stream"),
            );
            *req.body_mut() = Some(bytes.into());
        }
        Ok(req)
    }
    fn error(self, status: u16) -> Fault {
        Fault::Http {
            step: self,
            status,
            property: None,
        }
    }
}

// RFC 9110 §13.1.1：仅回送单个强实体标签。不能让弱标签、通配符或标签列表
// 意外放宽覆盖条件。无强标签的服务仍按单台电脑上传的约定工作。
fn strong_etag(tag: &header::HeaderValue) -> bool {
    matches!(tag.as_bytes(), [b'"', opaque @ .., b'"']
        if opaque.iter().all(|&b| b >= 0x21 && b != b'"' && b != 0x7f))
}

async fn exchange(
    dav: &dyn Transport,
    p: &Pair,
    outgoing: Option<Snapshot>,
    probe_only: bool,
) -> Result<Option<Snapshot>, Fault> {
    let base = p.validate()?;
    let send = |step: Step, body: Option<Vec<u8>>, condition| {
        let request = step.request(p, &base, body, condition);
        async move {
            dav.send(request?).await.map_err(|fault| match fault {
                Fault::Network => Fault::Connection { step },
                other => other,
            })
        }
    };
    // 连接验证仅验证用户给出的目录。首传前子目录和快照均可不存在。
    if probe_only {
        check_collection(Step::Base, send(Step::Base, None, None).await?)?;
        return Ok(None);
    }
    let current = send(Step::Read, None, None).await?;
    let prev = match current.status {
        200 => Some(open(&p.secret, &current.body)?),
        404 if outgoing.is_none() => return Err(Step::Read.error(404)),
        404 | 409 => {
            // 坚果云缺父目录时 GET 可返回 409。只有父目录明确 404 且 MKCOL
            // 确实创建成功，才能把这种冲突视为首次上传；并发创建留给下次重试。
            let parent = send(Step::Folder, None, None).await?;
            if parent.status == 404 {
                if outgoing.is_none() {
                    return Err(Step::Folder.error(404));
                }
                let created = send(Step::Create, None, None).await?;
                if created.status != 201 {
                    return Err(Step::Create.error(created.status));
                }
            } else {
                check_collection(Step::Folder, parent)?;
                if current.status == 409 {
                    return Err(Step::Read.error(409));
                }
            }
            None
        }
        code => return Err(Step::Read.error(code)),
    };
    let Some(s) = outgoing else { return Ok(prev) };
    accept(prev.as_ref(), &s)?;
    let bytes = seal(&p.secret, &s)?;
    let condition = if prev.is_none() {
        Some((header::IF_NONE_MATCH, header::HeaderValue::from_static("*")))
    } else {
        current
            .etag
            .filter(strong_etag)
            .map(|tag| (header::IF_MATCH, tag))
    };
    let written = send(Step::Upload, Some(bytes), condition).await?;
    if !matches!(written.status, 200 | 201 | 204) {
        return Err(Step::Upload.error(written.status));
    }
    Ok(Some(s))
}

use crate::state::AppState;
#[cfg(desktop)]
use tauri::Manager;
use tauri::State;

#[derive(Default)]
pub(crate) struct Controller {
    // 一次至多一个网络事务。清空不等待 I/O；代次门禁阻止迟到写回。
    serial: tokio::sync::Mutex<()>,
    generation: std::sync::Mutex<(u64, Option<Fault>)>,
    cancel: tokio::sync::Notify,
    #[cfg(desktop)]
    pub(crate) changed: tokio::sync::Notify,
}

fn file(state: &AppState) -> std::path::PathBuf {
    state.paths.root().join("webdav.v1")
}

pub(crate) fn clear(state: &AppState) -> Result<(), Fault> {
    let mut gate = state.webdav.generation.lock().unwrap();
    gate.0 += 1;
    state.webdav.cancel.notify_waiters();
    match std::fs::remove_file(file(state)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err(Fault::Local),
    }
    gate.1 = None;
    Ok(())
}

#[tauri::command]
pub fn webdav_status(state: State<'_, AppState>) -> View {
    let gate = state.webdav.generation.lock().unwrap();
    match load(&file(&state), &state.vault) {
        Ok(Some(record)) => View {
            error: gate.1,
            ..record.view()
        },
        Ok(None) => View::default(),
        Err(error) => View {
            error: Some(error),
            ..Default::default()
        },
    }
}

#[tauri::command]
pub fn webdav_disable(state: State<'_, AppState>) -> Result<(), Fault> {
    clear(&state)
}

#[cfg(desktop)]
fn project_entries(
    entries: &[quota_core::ProviderEntry],
    results: &HashMap<String, crate::state::EntryState>,
    slots: &mut HashMap<String, String>,
) -> Vec<Row> {
    let mut next = HashMap::new();
    let rows = entries
        .iter()
        .filter(|p| p.enabled)
        .filter_map(|p| {
            let provider = match &p.kind {
                quota_core::ProviderKind::Native { provider } => provider.as_str(),
                quota_core::ProviderKind::Template(_) => "template",
                quota_core::ProviderKind::Script(_) => "script",
            };
            let result = results.get(&p.id)?;
            if result.source.as_deref() != Some(&crate::commands::source_fingerprint(p)) {
                return None;
            }
            let mut row = project(provider, result.at?, result.data.as_deref()?)?;
            let slot = slots
                .remove(&p.id)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            row.name = Some(p.name.clone());
            row.slot = Some(slot.clone());
            next.insert(p.id.clone(), slot);
            Some(row)
        })
        .collect();
    *slots = next;
    rows
}

#[cfg(desktop)]
fn collect(
    state: &AppState,
    slots: &mut HashMap<String, String>,
) -> Result<Option<Snapshot>, Fault> {
    let cfg = state.load_config().map_err(|_| Fault::Local)?;
    let rows = project_entries(&cfg.providers, &state.results.read().unwrap(), slots);
    Ok((!rows.is_empty()).then(|| Snapshot {
        published: crate::state::now_ms(),
        rows,
    }))
}

// 角色由编译目标决定，WebView 不能指定读写方向或复用旧口令更换地址。
async fn run(state: &AppState, new: Option<Pair>, test: bool) -> Result<View, Fault> {
    let ctl = &state.webdav;
    let epoch = ctl.generation.lock().unwrap().0;
    let _one = ctl.serial.lock().await;
    let cancelled = ctl.cancel.notified();
    if ctl.generation.lock().unwrap().0 != epoch {
        return Err(Fault::Changed);
    }
    let path = file(state);
    let replacing = new.is_some();
    let mut record = match new {
        Some(pair) => Record {
            pair,
            slots: HashMap::new(),
            snapshot: None,
        },
        None => match load(&path, &state.vault)? {
            Some(r) => r,
            None => return Ok(View::default()),
        },
    };
    let client = Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| Fault::Network)?;
    #[cfg(desktop)]
    let outgoing = if test {
        None
    } else {
        collect(state, &mut record.slots)?
    };
    #[cfg(not(desktop))]
    let outgoing = None;
    let waiting = cfg!(desktop) && outgoing.is_none();
    if waiting && !replacing {
        return Err(Fault::NoSamples);
    }
    if let Some(s) = &outgoing {
        accept(record.snapshot.as_ref(), s)?;
    }
    let result = tokio::select! {
        biased;
        _=cancelled=>return Err(Fault::Changed),
        r=exchange(&client,&record.pair,outgoing,test || waiting)=>r,
    };
    let mut gate = ctl.generation.lock().unwrap();
    if gate.0 != epoch {
        return Err(Fault::Changed);
    }
    let commit = || -> Result<View, Fault> {
        let next = result?;
        if test {
            return Ok(View::default());
        }
        // 无样本的桌面初次配置只验证目录，等待首次成功查询；手机必须拿到有效快照。
        if !waiting {
            let s = next.ok_or(Fault::Missing)?;
            accept(record.snapshot.as_ref(), &s)?;
            record.snapshot = Some(s);
        }
        save(&path, &state.vault, &record)?;
        Ok(record.view())
    };
    let outcome = commit();
    if !test && (!replacing || outcome.is_ok()) {
        gate.1 = outcome.as_ref().err().copied();
        if replacing {
            gate.0 += 1
        }
    }
    outcome
}

#[tauri::command]
pub async fn webdav_configure(
    state: State<'_, AppState>,
    pair: Pair,
    test: bool,
) -> Result<View, Fault> {
    Box::pin(run(&state, Some(pair), test)).await
}
#[tauri::command]
pub async fn webdav_sync(state: State<'_, AppState>) -> Result<View, Fault> {
    Box::pin(run(&state, None, false)).await
}

// 在固定截止点采集一次，吸收窗口内全部唤醒；上传中到达的通知仍留给下一批。
#[cfg(desktop)]
async fn batch(changed: &tokio::sync::Notify, next: tokio::time::Instant) {
    let deadline = next.max(tokio::time::Instant::now() + Duration::from_secs(3));
    loop {
        tokio::select! {
            biased;
            _=tokio::time::sleep_until(deadline)=>break,
            _=changed.notified()=>{}
        }
    }
}

// 失败只在下次成功或手动重试时再传。
#[cfg(desktop)]
pub(crate) fn spawn(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let mut next = tokio::time::Instant::now();
        loop {
            state.webdav.changed.notified().await;
            if !file(&state).exists() {
                continue;
            }
            batch(&state.webdav.changed, next).await;
            let _ = Box::pin(run(&state, None, false)).await;
            next = tokio::time::Instant::now() + Duration::from_secs(300);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use quota_core::{InMemoryStore, UsageData};
    use std::sync::Mutex;

    fn pair() -> Pair {
        Pair {
            base: "https://dav.jianguoyun.com/dav/".into(),
            user: "account@example.invalid".into(),
            password: uuid::Uuid::new_v4().to_string(),
            secret: uuid::Uuid::new_v4().to_string(),
        }
    }

    fn sample(at: u64) -> Snapshot {
        let data = UsageData {
            plan_name: Some("Codex（5h）".into()),
            used: Some(42.0),
            unit: Some("%".into()),
            reset_at: Some(1_800_000_000_000),
            extra: Some(serde_json::json!({"token":"never-forward"})),
            invalid_message: Some("private diagnostic".into()),
            ..Default::default()
        };
        let row = project("codex", at, &[data.clone(), data]).unwrap();
        Snapshot {
            published: at,
            rows: vec![row],
        }
    }

    #[test]
    fn only_safe_quota_fields_cross_the_boundary() {
        let s = sample(42);
        let json = serde_json::to_string(&s).unwrap();
        assert!(
            !json.contains("private") && !json.contains("never-forward") && !json.contains("extra")
        );
        assert_eq!(s.rows[0].windows.len(), 2);
        assert_eq!(s.rows[0].windows[0].remaining, Some(58.0));
        assert_eq!(s.rows[0].windows[0].label, "5h");
        let data = UsageData {
            unit: Some("%".into()),
            used: Some(20.),
            plan_name: Some("Antigravity（account@example.invalid · 5h）".into()),
            ..Default::default()
        };
        for id in ["claude", "codex", "gemini", "antigravity", "grok"] {
            let r = project(id, 5, std::slice::from_ref(&data)).unwrap();
            assert!(!serde_json::to_string(&r).unwrap().contains("example"));
        }
        for meta in quota_core::provider::metas() {
            assert!(
                project(meta.id, 5, std::slice::from_ref(&data)).is_some(),
                "{}",
                meta.id
            );
        }
        assert!(project("unknown-provider", 5, &[data]).is_none());
        assert!(project("claude", 5, &[]).is_none());
    }

    #[tokio::test]
    async fn agy_and_custom_periods_survive_encrypted_roundtrip() {
        let window = |plan: &str, used: f64, reset: i64, id: &str| UsageData {
            plan_name: Some(plan.into()),
            unit: Some("%".into()),
            used: Some(used),
            total: Some(100.0),
            reset_at: Some(reset),
            extra: Some(serde_json::json!({"pool_id": id})),
            ..Default::default()
        };
        let agy = project(
            "antigravity",
            42,
            &[
                window("Antigravity（Gemini · 5h）", 24., 1000, "private-id"),
                window("Antigravity（Gemini · week）", 57., 9000, "private-id"),
                window("Antigravity（private-a · 5h）", 10., 2000, "private-a"),
                window("Antigravity（private-a · week）", 62., 8000, "private-a"),
                window("Antigravity（private-b · week）", 77., 7000, "private-b"),
            ],
        )
        .unwrap();
        let custom = [
            window("five_hour", 13., 1000, "private"),
            window("week", 92., 9000, "private"),
            window("private", 20., 8000, "private"),
        ];
        let rows = vec![
            agy,
            project("script", 42, &custom).unwrap(),
            project("template", 42, &custom).unwrap(),
        ];
        let dav = MockDav::default();
        let pair = pair();
        exchange(
            &dav,
            &pair,
            Some(Snapshot {
                published: 43,
                rows,
            }),
            false,
        )
        .await
        .unwrap();
        let snapshot = exchange(&dav, &pair, None, false).await.unwrap().unwrap();
        assert!(
            !serde_json::to_string(&snapshot)
                .unwrap()
                .contains("private")
        );
        let windows = &snapshot.rows[0].windows;
        assert_eq!(windows.len(), 5);
        assert_eq!(
            (
                windows[0].label.as_str(),
                windows[0].remaining,
                windows[0].reset_at
            ),
            ("Gemini · 5h", Some(76.), Some(1000))
        );
        assert_eq!(
            (
                windows[1].label.as_str(),
                windows[1].remaining,
                windows[1].reset_at
            ),
            ("Gemini · week", Some(43.), Some(9000))
        );
        assert_eq!(windows[2].label, "#1 · 5h");
        assert_eq!(windows[3].label, "#1 · week");
        assert_eq!(windows[4].label, "#2 · week");
        for row in &snapshot.rows[1..] {
            assert_eq!(
                row.windows
                    .iter()
                    .map(|w| w.label.as_str())
                    .collect::<Vec<_>>(),
                ["5h", "week", ""]
            );
        }
    }

    #[tokio::test]
    async fn balances_counts_and_custom_windows_roundtrip_without_free_text() {
        let data = |remaining, unit: &str| UsageData {
            remaining: Some(remaining),
            unit: Some(unit.into()),
            plan_name: Some("private nickname".into()),
            invalid_message: Some("private reason".into()),
            extra: Some(serde_json::json!({"private":1})),
            ..Default::default()
        };
        let rows = vec![
            project("deepseek", 8, &[data(32.08, "CNY"), data(-1.25, "USD")]).unwrap(),
            project(
                "template",
                9,
                &[UsageData {
                    total: Some(500.0),
                    used: Some(21.0),
                    unit: Some("credits".into()),
                    ..Default::default()
                }],
            )
            .unwrap(),
            project(
                "script",
                10,
                &[
                    data(450.0, "private unit"),
                    UsageData {
                        used: Some(8.0),
                        ..Default::default()
                    },
                ],
            )
            .unwrap(),
        ];
        let dav = MockDav::default();
        let pair = pair();
        exchange(
            &dav,
            &pair,
            Some(Snapshot {
                published: 11,
                rows,
            }),
            false,
        )
        .await
        .unwrap();
        let result = exchange(&dav, &pair, None, false).await.unwrap().unwrap();
        let value = serde_json::to_value(result).unwrap();
        assert!(!value.to_string().contains("private"));
        assert_eq!(value["rows"][0]["windows"][0]["unit"], "CNY");
        assert_eq!(value["rows"][0]["windows"][1]["remaining"], -1.25);
        assert_eq!(value["rows"][1]["windows"][0]["remaining"], 479.0);
        assert_eq!(value["rows"][2]["windows"][0]["remaining"], 450.0);
        assert_eq!(value["rows"][2]["windows"][1]["used"], 8.0);
    }

    #[test]
    fn old_percent_payload_stays_readable() {
        let old:Snapshot=serde_json::from_str(r#"{"published":10,"rows":[{"provider":"codex","at":9,"windows":[{"label":"week","remaining":21.0,"reset_at":null}]}]}"#).unwrap();
        accept(None, &old).unwrap();
        assert_eq!(
            serde_json::to_value(old).unwrap()["rows"][0]["windows"][0]["unit"],
            "%"
        );
    }

    #[cfg(desktop)]
    #[tokio::test]
    async fn active_entry_names_roundtrip_only_inside_encrypted_snapshot() {
        use crate::{commands::source_fingerprint, state::EntryState};
        let mut entries: Vec<quota_core::ProviderEntry> = vec![];
        let mut results = HashMap::new();
        let mut slots = HashMap::new();
        for (i,kind) in [
            serde_json::json!({"type":"native","provider":"deepseek"}),
            serde_json::json!({"type":"template","request":{"url":"https://private.invalid"},"extract":{"remaining":"$.private"}}),
            serde_json::json!({"type":"script","code":"private code"}),
            serde_json::json!({"type":"script","code":"private two"}),
            serde_json::json!({"type":"native","provider":"claude"}),
            serde_json::json!({"type":"native","provider":"openrouter"}),
        ].into_iter().enumerate(){
            let mut e:quota_core::ProviderEntry=serde_json::from_value(serde_json::json!({"id":format!("private-{i}"),"name":format!("电脑条目 {i}"),"kind":kind,"enabled":i!=4})).unwrap();
            let mut sample=EntryState::from_sample(vec![UsageData{remaining:Some(270.),..Default::default()}],10+i as u64,Some(&e.kind));
            sample.source=Some(std::sync::Arc::new(source_fingerprint(&e)));
            results.insert(e.id.clone(),sample);
            if i==5{e.use_proxy=true;}
            entries.push(e);
        }
        let rows = project_entries(&entries, &results, &mut slots);
        assert_eq!(
            rows.iter().map(|r| r.provider.as_str()).collect::<Vec<_>>(),
            ["deepseek", "template", "script", "script"]
        );
        assert_ne!(rows[2].slot, rows[3].slot);
        assert!(!serde_json::to_string(&rows).unwrap().contains("private"));
        let dav = MockDav::default();
        let p = pair();
        let first = Snapshot {
            published: 15,
            rows: rows.clone(),
        };
        exchange(&dav, &p, Some(first), false).await.unwrap();
        assert!(!String::from_utf8_lossy(&dav.0.lock().unwrap()).contains("电脑条目"));
        let phone = exchange(&dav, &p, None, false).await.unwrap().unwrap();
        let view = serde_json::to_value(phone).unwrap();
        for i in 0..4 {
            assert_eq!(view["rows"][i]["name"], format!("电脑条目 {i}"));
        }
        entries[2].name = "自定义 <测试> & 部门".into();
        entries.swap(2, 3);
        let new = project_entries(&entries, &results, &mut slots);
        assert_eq!(rows[2].slot, new[3].slot);
        assert_eq!(new[3].at, rows[2].at);
        assert_eq!(
            serde_json::to_value(&new[3]).unwrap()["name"],
            entries[3].name
        );
        let old = Snapshot {
            published: 15,
            rows,
        };
        let mut next = Snapshot {
            published: 20,
            rows: new,
        };
        next.rows[3].at = 1;
        assert_eq!(accept(Some(&old), &next), Err(Fault::Older));
    }

    #[test]
    fn no_ambient_authority_or_embedded_credentials() {
        for url in [
            "http://nas/dav",
            "https://name@nas/",
            "https://nas/dav?key=bad",
            "https://nas/#frag",
            "https://nas\\@elsewhere/",
            "https://nas/../folder",
            "file:///dav",
        ] {
            assert!(endpoint(url).is_err());
        }
        assert_eq!(
            endpoint("https://nas:5006/my/dav").unwrap().as_str(),
            "https://nas:5006/my/dav/"
        );
        let mut p = pair();
        p.secret = p.password.clone();
        assert!(p.validate().is_err());
    }

    const COLLECTION: &str = r#"<?xml version="1.0"?><D:multistatus xmlns:D="DAV:">
        <D:response><D:href>/dav/</D:href><D:propstat>
        <D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop>
        <D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#;

    struct Scenario {
        root: u16,
        body: String,
        folder: u16,
        get: u16,
        create: u16,
        put: u16,
        calls: Mutex<Vec<String>>,
    }

    impl Scenario {
        fn empty() -> Self {
            Self {
                root: 207,
                body: COLLECTION.into(),
                folder: 404,
                get: 409,
                create: 201,
                put: 201,
                calls: Mutex::default(),
            }
        }
    }

    #[async_trait::async_trait]
    impl Transport for Scenario {
        async fn send(&self, r: Request) -> Result<Reply, Fault> {
            let method = r.method().as_str();
            let path = r.url().path();
            self.calls.lock().unwrap().push(format!("{method} {path}"));
            let status = match (method, path) {
                ("PROPFIND", "/dav/") => self.root,
                ("PROPFIND", "/dav/QuotaTray/") => self.folder,
                ("GET", "/dav/QuotaTray/quota-v1.bin") => self.get,
                ("MKCOL", "/dav/QuotaTray/") => self.create,
                ("PUT", "/dav/QuotaTray/quota-v1.bin") => {
                    assert_eq!(r.headers()["if-none-match"], "*");
                    self.put
                }
                _ => panic!("unexpected WebDAV operation"),
            };
            Ok(Reply {
                status,
                body: self.body.as_bytes().to_vec(),
                etag: None,
            })
        }
    }

    #[tokio::test]
    async fn probe_only_verifies_base_even_when_first_snapshot_get_would_conflict() {
        let dav = Scenario::empty();
        assert!(exchange(&dav, &pair(), None, true).await.is_ok());
        assert_eq!(*dav.calls.lock().unwrap(), ["PROPFIND /dav/"]);
    }

    #[tokio::test]
    async fn probe_requires_successful_collection_not_just_207() {
        for body in [
            "<html/>".to_string(),
            COLLECTION.replace("200 OK", "403 Forbidden"),
            COLLECTION.replace("<D:collection/>", ""),
        ] {
            let dav = Scenario {
                body,
                get: 404,
                ..Scenario::empty()
            };
            assert!(exchange(&dav, &pair(), None, true).await.is_err());
        }
    }

    #[tokio::test]
    async fn empty_cloud_conflict_creates_only_after_confirmed_missing_parent() {
        let dav = Scenario::empty();
        assert!(
            exchange(&dav, &pair(), Some(sample(10)), false)
                .await
                .is_ok()
        );
        assert_eq!(
            *dav.calls.lock().unwrap(),
            [
                "GET /dav/QuotaTray/quota-v1.bin",
                "PROPFIND /dav/QuotaTray/",
                "MKCOL /dav/QuotaTray/",
                "PUT /dav/QuotaTray/quota-v1.bin"
            ]
        );
        for folder in [207, 403, 409, 500] {
            let dav = Scenario {
                folder,
                ..Scenario::empty()
            };
            assert!(
                exchange(&dav, &pair(), Some(sample(10)), false)
                    .await
                    .is_err()
            );
            assert_eq!(dav.calls.lock().unwrap().len(), 2);
        }
    }

    #[tokio::test]
    async fn no_fallback_to_unconditional_put_after_first_write_race() {
        for (create, put, step, code, count) in [
            (405, 201, Step::Create, 405, 3),
            (201, 412, Step::Upload, 412, 4),
        ] {
            let dav = Scenario {
                create,
                put,
                ..Scenario::empty()
            };
            assert_eq!(
                exchange(&dav, &pair(), Some(sample(10)), false).await.err(),
                Some(step.error(code))
            );
            assert_eq!(dav.calls.lock().unwrap().len(), count);
        }
    }

    #[tokio::test]
    async fn probe_distinguishes_http_failure_from_property_denial() {
        let mut dav = Scenario {
            root: 302,
            ..Scenario::empty()
        };
        assert_eq!(
            exchange(&dav, &pair(), None, true).await.err(),
            Some(Step::Base.error(302))
        );
        dav.root = 207;
        dav.body = COLLECTION.replace("200 OK", "403 Forbidden");
        assert_eq!(
            exchange(&dav, &pair(), None, true).await.err(),
            Some(Fault::Http {
                step: Step::Base,
                status: 207,
                property: Some(403)
            })
        );
    }

    #[tokio::test]
    async fn phone_diagnoses_missing_parent_without_writing_and_never_echoes_server_text() {
        let dav = Scenario {
            body: "private server detail".into(),
            ..Scenario::empty()
        };
        let error = exchange(&dav, &pair(), None, false).await.err().unwrap();
        assert_eq!(
            *dav.calls.lock().unwrap(),
            [
                "GET /dav/QuotaTray/quota-v1.bin",
                "PROPFIND /dav/QuotaTray/"
            ]
        );
        assert_eq!(
            serde_json::to_value(error).unwrap(),
            serde_json::json!({"http":{"step":"folder","status":404}})
        );
    }

    #[derive(Default)]
    struct MockDav(Mutex<Vec<u8>>);
    #[async_trait::async_trait]
    impl Transport for MockDav {
        async fn send(&self, request: reqwest::Request) -> Result<Reply, Fault> {
            assert!(
                request
                    .headers()
                    .get("authorization")
                    .unwrap()
                    .is_sensitive()
            );
            let mut cloud = self.0.lock().unwrap();
            let (status, body) = match request.method().as_str() {
                "PROPFIND" => {
                    assert_eq!(request.headers()["depth"], "0");
                    assert!(
                        request
                            .body()
                            .unwrap()
                            .as_bytes()
                            .unwrap()
                            .ends_with(b"</d:propfind>")
                    );
                    (207, COLLECTION.as_bytes().to_vec())
                }
                "MKCOL" => (201, vec![]),
                "GET" if cloud.is_empty() => (404, vec![]),
                "GET" => (200, cloud.clone()),
                "PUT" => {
                    assert_eq!(request.url().path(), "/dav/QuotaTray/quota-v1.bin");
                    if cloud.is_empty() {
                        assert_eq!(request.headers()["if-none-match"], "*");
                    }
                    *cloud = request.body().unwrap().as_bytes().unwrap().to_vec();
                    (201, vec![])
                }
                _ => panic!("unexpected method"),
            };
            Ok(Reply {
                status,
                body,
                etag: None,
            })
        }
    }

    #[test]
    fn malformed_reset_or_empty_percent_does_not_break_good_windows() {
        let data = [
            UsageData {
                remaining: Some(8.),
                reset_at: Some(i64::MAX),
                ..Default::default()
            },
            UsageData {
                reset_at: Some(0),
                ..Default::default()
            },
            UsageData {
                unit: Some("%".into()),
                total: Some(100.),
                ..Default::default()
            },
        ];
        let row = project("script", 12, &data).unwrap();
        assert_eq!(row.windows.len(), 1);
        assert_eq!(row.windows[0].reset_at, None);
        assert_eq!(row.windows[0].remaining, Some(8.));
        let mut snapshot = sample(15);
        snapshot.rows.push(row);
        assert!(accept(None, &snapshot).is_ok());
    }

    #[test]
    fn only_a_single_strong_etag_can_be_used_for_replacement() {
        for value in ["*", r#"W/"abc""#, r#""one","two""#, r#""a b""#, "unquoted"] {
            assert!(!strong_etag(&header::HeaderValue::from_static(value)));
        }
        assert!(strong_etag(&header::HeaderValue::from_static(r#""rev,2""#)));
    }

    #[tokio::test]
    async fn existing_snapshot_update_honors_strong_validator_and_stops_on_conflict() {
        struct Race {
            before: Vec<u8>,
            puts: Mutex<Vec<Option<header::HeaderValue>>>,
        }
        #[async_trait::async_trait]
        impl Transport for Race {
            async fn send(&self, request: Request) -> Result<Reply, Fault> {
                match request.method().as_str() {
                    "GET" => Ok(Reply {
                        status: 200,
                        body: self.before.clone(),
                        etag: Some(header::HeaderValue::from_static(r#""prior""#)),
                    }),
                    "PUT" => {
                        self.puts
                            .lock()
                            .unwrap()
                            .push(request.headers().get(header::IF_MATCH).cloned());
                        Ok(Reply {
                            status: 412,
                            body: vec![],
                            etag: None,
                        })
                    }
                    _ => panic!("unexpected request"),
                }
            }
        }
        let p = pair();
        let race = Race {
            before: seal(&p.secret, &sample(10)).unwrap(),
            puts: Mutex::default(),
        };
        let result = exchange(&race, &p, Some(sample(12)), false).await;
        assert_eq!(result.err(), Some(Step::Upload.error(412)));
        assert_eq!(
            *race.puts.lock().unwrap(),
            [Some(header::HeaderValue::from_static(r#""prior""#))]
        );
    }

    #[tokio::test]
    async fn two_devices_mock_dav_wrong_pair_replay_and_tamper() {
        let dav = MockDav::default();
        let p = pair();
        assert!(exchange(&dav, &p, None, true).await.unwrap().is_none());
        assert!(dav.0.lock().unwrap().is_empty());
        exchange(&dav, &p, Some(sample(42)), false).await.unwrap();
        let first = dav.0.lock().unwrap().clone();
        assert!(!String::from_utf8_lossy(&first).contains("codex"));
        let mut phone = pair();
        phone.secret = p.secret.clone();
        let good = exchange(&dav, &phone, None, false).await.unwrap().unwrap();
        assert_eq!(good.rows[0].at, 42);
        assert_eq!(good.rows[0].windows[0].reset_at, Some(1_800_000_000_000));
        assert!(
            exchange(&dav, &pair(), Some(sample(50)), false)
                .await
                .is_err()
        );
        assert_eq!(*dav.0.lock().unwrap(), first);
        assert!(accept(Some(&good), &sample(40)).is_err());
        let mut republished = sample(39);
        republished.published = 55;
        assert!(matches!(
            accept(Some(&good), &republished),
            Err(Fault::Older)
        ));
        assert!(accept(Some(&good), &sample(42)).is_ok());
        *dav.0.lock().unwrap().last_mut().unwrap() ^= 1;
        assert!(exchange(&dav, &phone, None, false).await.is_err());
    }

    #[cfg(desktop)]
    #[tokio::test(start_paused = true)]
    async fn throttle_coalesces_bursts_and_observes_the_cooldown() {
        let changed = tokio::sync::Notify::new();
        let start = tokio::time::Instant::now();
        changed.notify_one();
        batch(&changed, start).await;
        assert_eq!(start.elapsed(), Duration::from_secs(3));
        let deadline = start + Duration::from_secs(303);
        changed.notify_one();
        batch(&changed, deadline).await;
        assert_eq!(tokio::time::Instant::now(), deadline);
        assert!(
            tokio::time::timeout(Duration::from_secs(1), changed.notified())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn rejects_login_pages_redirects_and_auth_errors() {
        struct Reject(u16);
        #[async_trait::async_trait]
        impl Transport for Reject {
            async fn send(&self, _: Request) -> Result<Reply, Fault> {
                Ok(Reply {
                    status: self.0,
                    etag: None,
                    body: b"private account error".to_vec(),
                })
            }
        }
        for code in [301, 401, 403, 429, 200, 503] {
            let error = if code == 200 {
                Fault::Invalid
            } else {
                Step::Read.error(code)
            };
            assert_eq!(
                exchange(&Reject(code), &pair(), None, false).await.err(),
                Some(error)
            );
        }
    }

    #[test]
    fn cache_is_local_encrypted_and_survives_restart() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&root).unwrap();
        let path = root.join("test.dat");
        let v = Vault::open(&InMemoryStore::new()).unwrap();
        let mut snapshot = sample(33);
        snapshot.rows[0].name = Some("Local display label".into());
        let record = Record {
            pair: pair(),
            slots: HashMap::new(),
            snapshot: Some(snapshot),
        };
        save(&path, &v, &record).unwrap();
        let bytes = std::fs::read_to_string(&path).unwrap();
        for s in [
            &record.pair.user,
            &record.pair.password,
            &record.pair.secret,
            &"codex".to_owned(),
            &"Local display label".to_owned(),
        ] {
            assert!(!bytes.contains(s));
        }
        assert!(bytes.starts_with("v1:"));
        assert!(load(&path, &Vault::open(&InMemoryStore::new()).unwrap()).is_err());
        let view = load(&path, &v).unwrap().unwrap().view();
        assert_eq!(view.rows[0].at, 33);
        assert_eq!(view.rows[0].name.as_deref(), Some("Local display label"));
        let dto = serde_json::to_string(&view).unwrap();
        assert!(!dto.contains("secret") && !dto.contains("password") && !dto.contains("account@"));
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}
