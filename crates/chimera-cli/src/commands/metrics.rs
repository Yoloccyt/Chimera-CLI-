//! `chimera metrics` — 一次性查看 Prometheus 文本指标（N9 最小形态）。
//!
//! 指标在运行进程内累积，经 `monitoring.prometheus.enabled` + env
//! `CHIMERA_METRICS_DUMP_PATH` 周期落盘（见 `experience_loop::attach_observability`）。
//! 本命令读取该落盘文件并打印（巡检/脚本消费）；未配置时给出启用指引。
//!
//! WHY 读落盘文件而非 fresh-bus 渲染：新进程的 bus 指标恒空，读运行进程的
//! 持久化快照才有真实数据。无 HTTP 端点（ADR-174 冻结 OTLP，用户裁决最小形态）。

use anyhow::{Context, Result};

/// 读取指定路径的 metrics dump 内容（纯函数，可测）。
/// `None` 路径或文件不存在 ⇒ `Ok(None)`；其它 IO 错误 ⇒ `Err`（带路径上下文）。
fn read_dump_at(path: Option<&str>) -> Result<Option<String>> {
    let path = match path {
        Some(p) => p,
        None => return Ok(None),
    };
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("读取 metrics dump 失败: {path}")),
    }
}

/// 执行 `chimera metrics`：打印落盘指标；未配置时给出启用指引。
pub async fn execute(json: bool) -> Result<()> {
    let env_path = std::env::var("CHIMERA_METRICS_DUMP_PATH").ok();
    match read_dump_at(env_path.as_deref())? {
        Some(text) => {
            if json {
                println!("{}", serde_json::json!({ "metrics": text }));
            } else {
                print!("{text}");
            }
        }
        None => {
            let hint = "未找到 metrics dump。启用方式：设 monitoring.prometheus.enabled=true \
                        且 env CHIMERA_METRICS_DUMP_PATH=<路径>，运行 chimera serve/tui 后指标周期落盘，再跑本命令。";
            if json {
                println!("{}", serde_json::json!({ "metrics": null, "hint": hint }));
            } else {
                println!("{hint}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn read_dump_at_none_path_yields_none() {
        assert_eq!(read_dump_at(None).unwrap(), None);
    }

    #[test]
    fn read_dump_at_missing_file_yields_none() {
        let missing = std::env::temp_dir().join("chimera_metrics_absent_9d3f.prom");
        let _ = std::fs::remove_file(&missing);
        assert_eq!(read_dump_at(Some(missing.to_str().unwrap())).unwrap(), None);
    }

    #[test]
    fn read_dump_at_existing_file_yields_content() {
        let path = std::env::temp_dir().join("chimera_metrics_test_9d3f.prom");
        std::fs::write(&path, "nexus_event 42\n").unwrap();
        let got = read_dump_at(Some(path.to_str().unwrap())).unwrap();
        assert_eq!(got.as_deref(), Some("nexus_event 42\n"));
        let _ = std::fs::remove_file(&path);
    }
}
