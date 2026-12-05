//! 官方 Antigravity CLI 的只读额度入口。

use serde::Deserialize;
use serde_json::json;

use crate::model::{QueryError, UsageData};

use super::{SourceError, is_region_message};

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
use windows::spawn_cli;

const NO_USAGE: &str = "官方 Antigravity CLI 未返回可用额度。请在官方 CLI 执行 /usage 查看原因。";

#[cfg(not(target_os = "android"))]
const MAX_REPORT_BYTES: u64 = 256 * 1024;

#[cfg(not(target_os = "android"))]
struct CliOutput {
    stdout: Vec<u8>,
    exit_success: bool,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "UPPERCASE")]
enum UsageReport {
    Success {
        num_turns: u32,
        command: UsageCommand,
    },
    Error {
        num_turns: u32,
        error: Option<String>,
    },
}

#[derive(Deserialize)]
struct UsageCommand {
    data: UsageGroups,
}

#[derive(Deserialize)]
struct UsageGroups {
    groups: Vec<UsageGroup>,
}

#[derive(Deserialize)]
struct UsageGroup {
    name: Option<String>,
    id: Option<String>,
    #[serde(alias = "groupId")]
    group_id: Option<String>,
    #[serde(alias = "poolId")]
    pool_id: Option<String>,
    disabled: Option<bool>,
    buckets: Vec<UsageBucket>,
}

#[derive(Deserialize)]
struct UsageBucket {
    id: Option<String>,
    remaining_fraction: Option<f64>,
    reset_time: Option<String>,
    disabled: Option<bool>,
}

fn usage_error(reported: Option<&str>) -> SourceError {
    // 只识别已知的官方错误语义，不把原始内容带入界面或日志。
    let message = reported.unwrap_or_default().to_ascii_lowercase();
    if reported.is_some_and(is_region_message) {
        return SourceError::RegionUnavailable { transient: false };
    }
    let explanation = if message.contains("eligibility check failed")
        || message.contains("account ineligible")
        || message.contains("not eligible for antigravity")
    {
        "官方 Antigravity CLI 的资格检查未通过。请在官方 CLI 查看具体原因。"
    } else if message.contains("authentication required") {
        "官方 Antigravity CLI 需要登录。请在 CLI 中确认登录状态。"
    } else if message.contains("authentication failed or timed out") {
        "官方 Antigravity CLI 认证失败或超时。请检查网络和 CLI 登录状态。"
    } else {
        NO_USAGE
    };
    QueryError::deterministic(explanation).into()
}

fn decode_usage(stdout: &[u8], exit_success: bool) -> Result<Vec<UsageData>, SourceError> {
    // 只接收无 agent 轮次的官方命令对象，不从 response 文本推断额度。
    let report: UsageReport =
        serde_json::from_slice(stdout).map_err(|_| QueryError::deterministic(NO_USAGE))?;
    let command = match report {
        UsageReport::Success {
            num_turns: 0,
            command,
        } if exit_success => command,
        UsageReport::Error {
            num_turns: 0,
            error,
        } => return Err(usage_error(error.as_deref())),
        _ => return Err(QueryError::deterministic(NO_USAGE).into()),
    };
    let groups = command
        .data
        .groups
        .into_iter()
        .map(|group| {
            let buckets: Vec<_> = group
                .buckets
                .into_iter()
                .map(|bucket| {
                    json!({
                        "bucketId": bucket.id,
                        "remainingFraction": bucket.remaining_fraction,
                        "resetTime": bucket.reset_time,
                        "disabled": bucket.disabled,
                    })
                })
                .collect();
            json!({
                "displayName": group.name,
                "groupId": group.group_id,
                "id": group.id,
                "poolId": group.pool_id,
                "disabled": group.disabled,
                "buckets": buckets,
            })
        })
        .collect::<Vec<_>>();
    // 与桌面通道共用归一化：同一技术标识映射到同一窗口键，不按展示名推断池等价。
    super::parse_quota_summary(&json!({ "groups": groups }))
        .map_err(|_| QueryError::deterministic(NO_USAGE).into())
}

#[cfg(any(not(target_os = "android"), test))]
fn with_cli_path(mut rows: Vec<UsageData>, path: &std::path::Path) -> Vec<UsageData> {
    let actual_path = path.to_string_lossy();
    for row in &mut rows {
        let extra = row.extra.get_or_insert_with(|| json!({}));
        if let Some(obj) = extra.as_object_mut() {
            obj.insert("antigravity_cli_path".into(), json!(actual_path));
        }
    }
    rows
}

/// 传给官方 CLI 的环境变量。`AGY_CLI_DISABLE_AUTO_UPDATE` 只有 `true` 才被 agy 识别为禁用
/// 自更新（官方文档 troubleshooting 的写法）；旧取值 `1` 会被忽略，自更新器照常按 15 分钟
/// TTL 运行，并在窗口外派生一个后台更新子进程。
#[cfg(any(not(target_os = "android"), test))]
fn cli_env() -> [(&'static str, &'static str); 1] {
    [("AGY_CLI_DISABLE_AUTO_UPDATE", "true")]
}

/// `agy --print /usage` 的参数表。`--print-timeout` 与外层 CLI 预算
/// （`super::OFFICIAL_CLI_BUDGET`）对齐。实测它不约束启动与认证阶段、会截断
/// agent 轮次；是否约束 `/usage` 本身未实测——若约束，取值短于外层预算会在
/// 外层预算耗尽前自行中止慢查询，使放宽失效。外层仍以 30 秒硬截止
/// 兜底，取消查询时终止 CLI。
#[cfg(any(not(target_os = "android"), test))]
fn query_args() -> [&'static str; 10] {
    [
        "--settings",
        r#"{"disableSlashCommands":false}"#,
        "--print",
        "/usage",
        "--output-format",
        "json",
        "--print-timeout",
        "30s",
        "--log-file",
        if cfg!(target_os = "windows") {
            "NUL"
        } else {
            "/dev/null"
        },
    ]
}

#[cfg(not(any(target_os = "android", target_os = "windows")))]
fn spawn_cli(
    program: &std::path::Path,
    args: &[&str],
    cwd: &std::path::Path,
    env: &[(&str, &str)],
) -> std::io::Result<impl Future<Output = std::io::Result<CliOutput>> + use<>> {
    use std::{io, process::Stdio};
    use tokio::io::AsyncReadExt;
    let mut child = tokio::process::Command::new(program)
        .args(args)
        .current_dir(cwd)
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    Ok(async move {
        let mut stdout = Vec::new();
        child
            .stdout
            .take()
            .expect("official CLI stdout is piped")
            .take(MAX_REPORT_BYTES + 1)
            .read_to_end(&mut stdout)
            .await?;
        if stdout.len() as u64 > MAX_REPORT_BYTES {
            return Err(io::Error::from(io::ErrorKind::InvalidData));
        }
        Ok(CliOutput {
            stdout,
            exit_success: child.wait().await?.success(),
        })
    })
}

#[cfg(not(target_os = "android"))]
pub(super) async fn query() -> Result<Vec<UsageData>, SourceError> {
    const NO_INSTALL: &str = "未找到官方 Antigravity CLI。请按配置指引安装并登录同一账号。";
    let binary = if cfg!(target_os = "windows") {
        dirs::data_local_dir().map(|dir| dir.join("agy").join("bin").join("agy.exe"))
    } else if cfg!(any(target_os = "macos", target_os = "linux")) {
        dirs::home_dir().map(|dir| dir.join(".local").join("bin").join("agy"))
    } else {
        None
    }
    .ok_or_else(|| QueryError::deterministic(NO_INSTALL))?;
    // 仅执行官方默认位置的二进制，不经过 PATH 上的同名脚本或 shell。
    let result =
        spawn_cli(&binary, &query_args(), &std::env::temp_dir(), &cli_env()).map_err(|err| {
            let message = if err.kind() == std::io::ErrorKind::NotFound {
                NO_INSTALL
            } else {
                "无法启动官方 Antigravity CLI。请检查 CLI 安装。"
            };
            QueryError::deterministic(message)
        })?;
    let output = result
        .await
        .map_err(|_| QueryError::deterministic(NO_USAGE))?;
    // 官方的失败诊断位于 JSON error 字段；非零退出不能丢掉它，也不能采信额度。
    Ok(with_cli_path(
        decode_usage(&output.stdout, output.exit_success)?,
        &binary,
    ))
}

#[cfg(all(target_os = "android", test))]
pub(super) async fn query() -> Result<Vec<UsageData>, SourceError> {
    Err(QueryError::deterministic("官方 Antigravity CLI 仅支持桌面端。").into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::antigravity::CLI_SOURCE_LABEL;
    use serde_json::json;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn official_cli_has_no_console_and_cannot_spawn_children() {
        // 用当前测试程序代替 agy，并模拟它尝试启动一个控制台型 MCP 服务。
        const PROBE: &str = "QUOTATRAY_TEST_AGY_STDIN";
        if std::env::var_os(PROBE).is_some() {
            use std::io::Read;
            use std::os::windows::{io::AsRawHandle, process::CommandExt};
            use windows_sys::Win32::Foundation::ERROR_CHILD_PROCESS_BLOCKED;
            use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};
            use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

            let mut stdin = std::io::stdin();
            // SAFETY: stdin 在调用期间持有有效的标准输入句柄。
            let pipe = unsafe { GetFileType(stdin.as_raw_handle()) } == FILE_TYPE_PIPE;
            let console = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open("CONIN$")
                .is_ok();
            let eof = stdin.read(&mut [0]).unwrap() == 0;
            let blocked = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--list")
                .creation_flags(CREATE_NO_WINDOW)
                .stdout(std::process::Stdio::null())
                .status()
                .is_err_and(|err| err.raw_os_error() == Some(ERROR_CHILD_PROCESS_BLOCKED as i32));
            println!("pipe={pipe}, console={console}, eof={eof}, blocked={blocked}");
            return;
        }

        let pending = spawn_cli(
            &std::env::current_exe().unwrap(),
            &[
                "official_cli_has_no_console_and_cannot_spawn_children",
                "--nocapture",
            ],
            &std::env::temp_dir(),
            &[(PROBE, "1")],
        )
        .unwrap();
        let output = tokio::time::timeout(std::time::Duration::from_secs(5), pending)
            .await
            .expect("启动后应立即看到 stdin EOF")
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.exit_success
                && stdout.contains("pipe=true, console=false, eof=true, blocked=true"),
            "{stdout}"
        );
    }

    #[test]
    fn official_cli_env_disables_auto_update_with_the_documented_value() {
        // agy 只把 `true` 识别为禁用自更新；`1` 会被忽略，更新器照常运行并派生后台更新进程。
        let mut cmd = tokio::process::Command::new("agy");
        cmd.envs(cli_env());
        let set: Vec<(String, Option<String>)> = cmd
            .as_std()
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert_eq!(
            set,
            vec![(
                "AGY_CLI_DISABLE_AUTO_UPDATE".to_string(),
                Some("true".to_string())
            )]
        );
    }

    /// 契约：`--print-timeout` 的取值与外层 CLI 预算一致（30 秒）。两处失配
    /// 时，要么 CLI 在外层预算之前自行中止慢查询、使放宽失效，要么该参数
    /// 形同虚设。
    #[test]
    fn print_timeout_argument_matches_the_outer_cli_budget() {
        use std::time::Duration;

        let args = query_args();
        let index = args
            .iter()
            .position(|arg| *arg == "--print-timeout")
            .expect("须传 --print-timeout");
        let value = args[index + 1];
        let Some(secs) = value.strip_suffix('s') else {
            panic!("--print-timeout 须以整秒给出：{value}")
        };
        assert_eq!(
            Duration::from_secs(secs.parse().expect("--print-timeout 须是整数秒")),
            crate::provider::antigravity::OFFICIAL_CLI_BUDGET
        );
    }

    #[test]
    fn exposes_the_actual_executable_path_without_losing_quota_metadata() {
        let rows = vec![UsageData {
            used: Some(12.0),
            extra: Some(json!({"window_key":"Antigravity::inferred-gemini::5h"})),
            ..Default::default()
        }];
        let path = std::path::Path::new(r"C:\Apps\Antigravity CLI\agy.exe");
        let result = with_cli_path(rows, path);
        assert_eq!(
            result[0].extra.as_ref().unwrap()["antigravity_cli_path"],
            r"C:\Apps\Antigravity CLI\agy.exe"
        );
        assert_eq!(
            result[0].extra.as_ref().unwrap()["window_key"],
            "Antigravity::inferred-gemini::5h"
        );
        assert_eq!(result[0].used, Some(12.0));
    }

    #[test]
    fn official_usage_json_keeps_desktop_pool_keys_and_reset_times() {
        let reply = json!({
            "status": "SUCCESS",
            "num_turns": 0,
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini",
                            "buckets": [{
                                "id": "gemini-5h",
                                "name": "5 hours",
                                "remaining_fraction": 0.615,
                                "reset_time": "2026-11-29T16:48:38Z"
                            }, {
                                "id": "gemini-weekly",
                                "name": "Weekly",
                                "remaining_fraction": 0.76
                            }]
                        },
                        {
                            "name": "Claude / GPT",
                            "buckets": [{
                                "id": "claude-gpt-5h",
                                "remaining_fraction": 1.0
                            }, {
                                "id": "claude-gpt-weekly",
                                "remaining_fraction": 0
                            }]
                        }
                    ]
                }
            }
        });
        let stdout = serde_json::to_vec(&reply).unwrap();
        let rows = decode_usage(&stdout, true).unwrap();
        assert!(decode_usage(&stdout, false).is_err());
        let observed = rows
            .iter()
            .map(|row| {
                (
                    row.extra.as_ref().unwrap()["window_key"].as_str().unwrap(),
                    crate::remaining_percent(row).unwrap(),
                    row.reset_at,
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            observed,
            vec![
                (
                    "Antigravity::inferred-gemini::5h",
                    61.5,
                    Some(1_795_970_918_000)
                ),
                ("Antigravity::inferred-gemini::week", 76.0, None),
                ("Antigravity::inferred-claude::5h", 100.0, None),
                ("Antigravity::inferred-claude::week", 0.0, None),
            ]
        );
    }

    #[test]
    fn preserves_explicit_pool_ids_shared_with_desktop_without_merging_other_pools() {
        let cli = json!({
            "status": "SUCCESS", "num_turns": 0,
            "command": {"data": {"groups": [
                {"id": "gemini-personal", "name": "Gemini",
                 "buckets": [{"id": "gemini-5h", "remaining_fraction": 0.80}]},
                {"group_id": "gemini-team", "name": "Gemini",
                 "buckets": [{"id": "gemini-5h", "remaining_fraction": 0.30}]},
                {"pool_id": "gemini-addon", "disabled": true, "buckets": []}
            ]}}
        });
        let desktop = json!({"groups": [
            {"groupId":"gemini-personal", "buckets":[{"bucketId":"gemini-5h", "remainingFraction":0.80}]},
            {"id":"gemini-team", "buckets":[{"bucketId":"gemini-5h", "remainingFraction":0.30}]},
            {"poolId":"gemini-addon", "disabled":true}
        ]});
        let cli = decode_usage(&serde_json::to_vec(&cli).unwrap(), true).unwrap();
        let desktop = super::super::parse_quota_summary(&desktop).unwrap();
        let fields = |rows: Vec<UsageData>| {
            rows.into_iter()
                .map(|row| {
                    let extra = row.extra.unwrap();
                    (
                        extra["window_key"].clone(),
                        extra["disabled_pool_ids"].clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(fields(cli), fields(desktop));
    }

    #[test]
    fn rejects_model_output_and_missing_quota_instead_of_recording_tokens() {
        for output in [
            br#"{"status":"SUCCESS","num_turns":1,"usage":{"total_tokens":42}}"#.as_slice(),
            br#"{"status":"SUCCESS","num_turns":0,"command":{"data":{"groups":[]}}}"#,
            br#"{"status":"ERROR","num_turns":0,"error":"fixture secret identity"}"#,
        ] {
            let err = decode_usage(output, true)
                .unwrap_err()
                .for_source(CLI_SOURCE_LABEL);
            assert!(!err.message().contains("fixture"));
            assert_eq!(err.detail(), None);
        }
    }

    #[test]
    fn official_cli_distinguishes_region_eligibility_and_sign_in() {
        for (reason, expected) in [
            (
                "Eligibility check failed: this service is not currently available in your location",
                "报告当前地区不可用",
            ),
            ("Eligibility check failed:", "资格检查未通过"),
            ("authentication required", "需要登录"),
            ("authentication failed or timed out", "认证失败或超时"),
        ] {
            let reply = json!({
                "status": "ERROR",
                "num_turns": 0,
                "error": format!("{reason} (fixture-private-account@example.test)"),
            });
            let err = decode_usage(&serde_json::to_vec(&reply).unwrap(), false)
                .unwrap_err()
                .for_source(CLI_SOURCE_LABEL);
            assert!(err.message().contains(expected), "{err}");
            assert!(!err.is_transient());
            assert!(!err.message().contains("example.test"));
            assert_eq!(err.detail(), None);
        }
    }

    #[test]
    fn region_error_suggests_proxy_tun_and_user_question_without_leaking_cli_output() {
        for reason in [
            "not currently available in your location",
            "not available in your location",
        ] {
            let reply = json!({
                "status": "ERROR",
                "num_turns": 0,
                "error": format!("{reason}: private-fixture@example.test"),
            });
            let err = decode_usage(&serde_json::to_vec(&reply).unwrap(), false)
                .unwrap_err()
                .for_source(CLI_SOURCE_LABEL);
            assert!(err.message().contains("核对账号关联地区"), "{err}");
            assert!(err.message().contains("检查网络代理是否可用"), "{err}");
            assert!(err.message().contains("是否开启 TUN 模式"), "{err}");
            assert!(err.message().contains("客户端本身的校验拦截"), "{err}");
            assert!(
                err.message()
                    .contains("我已经开启了代理，但是Antigravity仍显示地区不可用，如何解决"),
                "{err}"
            );
            assert!(!err.message().contains("private-fixture"));
            assert_eq!(err.detail(), None);
        }
        let other = usage_error(Some("authentication required")).for_source(CLI_SOURCE_LABEL);
        assert!(!other.message().contains("TUN"));
    }
}
