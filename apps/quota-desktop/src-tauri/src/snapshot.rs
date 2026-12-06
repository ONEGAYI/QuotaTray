//! 快照持久化：`~/.quotatray/cache.json`。
//!
//! 查询成功后写入 `{ id: { data, at, source_hash } }`，启动时按来源恢复到托盘与前端——
//! 重启先渲染上次成功结果（标注"上次于 N 分钟前"）再异步刷新，消除空窗
//! （GUI-spec §5）。文件格式由 serde 契约测试锁定。

use std::collections::BTreeMap;
use std::path::Path;

use quota_core::UsageData;
use serde::{Deserialize, Serialize};

/// 单条目的快照。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotEntry {
    pub data: Vec<UsageData>,
    /// 最后一次成功查询的时刻（Unix epoch 毫秒）。
    pub at: u64,
    /// 来源的 SHA-256 摘要；旧快照缺省，直到取得新样本再补写。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_hash: Option<String>,
}

/// 快照文件整体（顶层即 `{ id: { data, at, source_hash? } }` 映射，flatten 展开）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshots {
    #[serde(flatten)]
    pub entries: BTreeMap<String, SnapshotEntry>,
}

impl Snapshots {
    /// 加载快照；文件缺失或损坏返回空（快照是缓存，坏则弃之）。
    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    /// 原子保存（tmp + rename）。
    /// tmp 名含进程内递增序号：多查询并发触发的快照写盘不互踩。
    pub fn save(&self, path: &Path) -> Result<(), std::io::Error> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = path.with_extension(format!("json.{}.{}.tmp", std::process::id(), seq));
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })?;
        Ok(())
    }
}

/// FIPS 180-4 SHA-256，用于跨平台、跨重启的来源标识。只输出摘要，不记录输入。
pub(crate) fn sha256_hex(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut hash: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut padded = input.to_vec();
    padded.push(0x80);
    padded.resize((padded.len() + 8).next_multiple_of(64) - 8, 0);
    padded.extend_from_slice(&(input.len() as u64 * 8).to_be_bytes());
    for block in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (dst, word) in w.iter_mut().zip(block.as_chunks::<4>().0) {
            *dst = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let (x, y) = (w[i - 15], w[i - 2]);
            w[i] = w[i - 16]
                .wrapping_add(x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3))
                .wrapping_add(w[i - 7])
                .wrapping_add(y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10));
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = hash;
        for (word, k) in w.into_iter().zip(K) {
            let t1 = h
                .wrapping_add(e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25))
                .wrapping_add((e & f) ^ (!e & g))
                .wrapping_add(k)
                .wrapping_add(word);
            let t2 = (a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22))
                .wrapping_add((a & b) ^ (a & c) ^ (b & c));
            [a, b, c, d, e, f, g, h] = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
        }
        for (dst, v) in hash.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *dst = dst.wrapping_add(v);
        }
    }
    use std::fmt::Write;
    hash.iter()
        .fold(String::with_capacity(64), |mut out, word| {
            write!(out, "{word:08x}").unwrap();
            out
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(tag: &str) -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!(
            "quotatray-snapshot-{tag}-{}.json",
            std::process::id()
        ));
        p
    }

    fn sample() -> Snapshots {
        let data = UsageData {
            remaining: Some(62.97),
            unit: Some("CNY".into()),
            ..Default::default()
        };
        let mut entries = BTreeMap::new();
        entries.insert(
            "p1".into(),
            SnapshotEntry {
                data: vec![data],
                at: 1_755_000_000_000,
                source_hash: None,
            },
        );
        Snapshots { entries }
    }

    /// 契约：保存后加载 roundtrip 无损。
    #[test]
    fn save_load_roundtrip() {
        let path = temp_path("roundtrip");
        sample().save(&path).unwrap();
        assert_eq!(Snapshots::load(&path), sample());
        let _ = std::fs::remove_file(&path);
    }

    /// 契约：文件格式为 spec 规定的顶层 `{ id: { data, at } }`（无外层包装）。
    #[test]
    fn file_shape_is_flat_id_map() {
        let path = temp_path("shape");
        sample().save(&path).unwrap();
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(raw.get("p1").is_some(), "顶层应直接是 id 映射：{raw}");
        assert_eq!(raw["p1"]["at"], 1_755_000_000_000_i64);
        assert_eq!(raw["p1"]["data"][0]["remaining"], 62.97);
        assert_eq!(raw["p1"]["data"][0]["unit"], "CNY");
        let _ = std::fs::remove_file(&path);
    }

    /// 契约：损坏的快照返回空（缓存语义，不阻断启动）。
    #[test]
    fn round2_sha256_standard_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn corrupted_falls_back_to_empty() {
        let path = temp_path("corrupted");
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(Snapshots::load(&path), Snapshots::default());
        let _ = std::fs::remove_file(&path);
    }
}
