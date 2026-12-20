//! 主题八：契约头一致性 —— CRATE-CONTRACT 头与磁盘实况必须逐字对齐。
//!
//! # 本模块锁什么
//! 契约头（`//! CRATE-CONTRACT BEGIN … END`）是「机器派生字段」
//! （`BACKEND` / `PRODUCERS` / `CONSUMERS` / `MATURITY`，由
//! `scripts/crate_contract.py` 从磁盘派生）与「人工维护叙述」（模块面
//! LIVE/GATED/RETIRED、ADR 引用）**同处一处**的声明面。它一旦与磁盘脱节，
//! 读者会按过期声明做决策 —— 例如「`config` 是 GATED，可自由改动」
//! 「`with_text_encoder` 仍接在 L2 上」「`nmc-encoder` 还有 3 个生产消费者」。
//!
//! # 与既有 47 个 target 的分工（不重复）
//! 既有 target 全部锁**运行时行为**；本模块只锁**源码文本与磁盘清单的一致性**，
//! 不驱动任何 runtime，因此：
//! - 源码文本用 `include_str!` 在编译期取（改契约头即改测试输入，零手工同步）；
//! - 磁盘事实（`docs/architecture/ADR-*.md` 列表、`crates/*/Cargo.toml` 依赖行）
//!   用运行期 `CARGO_MANIFEST_DIR` + `../..` 拼工作区根后**现取** ——
//!   `include_str!` 只能读编译期路径，目录列举必须运行期做。
//!
//! # 复刻口径的边界（fail-closed，不静默放过）
//! `BACKEND` / `CONSUMERS` 的**权威裁决者**是 `py scripts/crate_contract.py --check`
//! （G-59）。本模块只复刻它的两条判定链中与本波次相关的分支，并在复刻前提
//! 不再成立时**显式失败**（要求回到脚本复核），绝不退化成「恒真」。
//!
//! # 违反后果
//! ① 后续波次据「GATED / 无生产消费方」误判可自由删改**已装配**的面；
//! ② 悬空 ADR 引用让读者无法追溯裁决（权威源在磁盘上不存在）；
//! ③ 机器派生字段与磁盘判定不一致会让 `crate_contract.py --check` 长期报 GAP，
//!    既有红基线只增不减。

#![allow(clippy::unwrap_used, clippy::expect_used)]
// 测试代码惯用法；E-5 棘轮只针对生产码（check_lint_ratchet.py V2 对文件头 inner allow 的集成测试单元整文件豁免）

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

const REPO_WIKI_LIB: &str = include_str!("../../src/lib.rs");
const REPO_WIKI_SKILLS: &str = include_str!("../../src/skills.rs");
const GSOE_LIB: &str = include_str!("../../../gsoe-evolution/src/lib.rs");
const NMC_LIB: &str = include_str!("../../../nmc-encoder/src/lib.rs");

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

/// 去掉 `//!` 前缀后逐行 trim 并以单空格连接。
///
/// WHY 需要它：契约头的过期记述常跨行断句（`… 接入 L2` / `//!   nmc-encoder …`），
/// 逐行 `contains` 会漏判；连接后整句可被机械检索。
fn joined_doc(text: &str) -> String {
    text.lines()
        .map(|line| line.trim_start_matches("//!").trim())
        .collect::<Vec<_>>()
        .join(" ")
}

/// 取契约头里的 `//! KEY: value` 行（值原样返回，不做归一）。
fn contract_field(text: &str, key: &str) -> String {
    let prefix = format!("//! {key}:");
    let line = text
        .lines()
        .find(|line| line.trim_start().starts_with(&prefix))
        .unwrap_or_else(|| panic!("契约头缺少 `{key}:` 行"));
    line.trim_start()
        .trim_start_matches(&prefix)
        .trim()
        .to_string()
}

/// 扫出文本里全部 `ADR-xxx` 记号（含 `ADR-L5-5` 这类带连字符的占位编号）。
fn adr_refs(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut rest = text;
    while let Some(pos) = rest.find("ADR-") {
        let tail = &rest[pos + 4..];
        let len = tail
            .char_indices()
            .take_while(|(_, c)| c.is_ascii_alphanumeric() || *c == '-')
            .map(|(idx, c)| idx + c.len_utf8())
            .last()
            .unwrap_or(0);
        let token = tail[..len].trim_end_matches('-');
        if !token.is_empty() {
            out.insert(format!("ADR-{token}"));
        }
        rest = &tail[len..];
    }
    out
}

/// `docs/architecture/` 下的 `ADR-*.md` 文件名集合（运行期现取）。
fn adr_file_names() -> BTreeSet<String> {
    let dir = workspace_root().join("docs").join("architecture");
    let entries = fs::read_dir(&dir).unwrap_or_else(|e| panic!("无法列举 {}: {e}", dir.display()));
    let mut out = BTreeSet::new();
    for entry in entries {
        let entry = entry.unwrap_or_else(|e| panic!("read_dir 条目读取失败: {e}"));
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("ADR-") && name.ends_with(".md") {
            out.insert(name);
        }
    }
    out
}

/// 断言 `label` 引用的每个 ADR 编号在磁盘上都有对应文件。
fn assert_adrs_exist(label: &str, text: &str) {
    let files = adr_file_names();
    assert!(
        !files.is_empty(),
        "docs/architecture 下未列举到任何 ADR-*.md —— 目录列举失效，判定不可信"
    );
    let refs = adr_refs(text);
    assert!(
        !refs.is_empty(),
        "{label} 未解析出任何 ADR 引用 —— 扫描器失效，判定不可信"
    );
    for reference in &refs {
        let exact = format!("{reference}.md");
        let prefixed = format!("{reference}-");
        let hit = files
            .iter()
            .any(|f| f == &exact || f.starts_with(&prefixed));
        assert!(
            hit,
            "{label} 引用 `{reference}`，但 docs/architecture 下不存在对应 ADR 文件（悬空权威源）"
        );
    }
}

fn strip_comment(line: &str) -> &str {
    match line.find('#') {
        Some(idx) => &line[..idx],
        None => line,
    }
}

fn is_normal_section(section: &str) -> bool {
    section == "dependencies" || section.ends_with(".dependencies")
}

fn inline_dep_name(section: &str) -> Option<String> {
    let marker = "dependencies.";
    let idx = section.rfind(marker)?;
    let name = section[idx + marker.len()..].trim().trim_matches('"');
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

fn is_optional(value: &str) -> bool {
    value.replace(' ', "").contains("optional=true")
}

/// 清单里「非 optional 的 normal 依赖」名字集合。
///
/// 复刻 `scripts/crate_contract.py::declared_production` 的口径：
/// `[dependencies]` / `[target.*.dependencies]` 段与 `dependencies.<name>` 内联表，
/// 排除 `optional = true`；`dev-dependencies` / `build-dependencies` /
/// `workspace.dependencies` 一律不算装配面。
fn declared_dep_names(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut section = String::new();
    let mut inline: Option<(String, bool)> = None;
    for raw in text.lines() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            if let Some((name, optional)) = inline.take() {
                if !optional {
                    out.insert(name);
                }
            }
            section = line
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim()
                .to_string();
            inline = inline_dep_name(&section).map(|name| (name, false));
            continue;
        }
        if let Some((_, optional)) = inline.as_mut() {
            if is_optional(line) {
                *optional = true;
            }
            continue;
        }
        if !is_normal_section(&section) {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            if is_optional(value) {
                continue;
            }
            out.insert(key.trim().trim_matches('"').to_string());
        }
    }
    if let Some((name, optional)) = inline.take() {
        if !optional {
            out.insert(name);
        }
    }
    out
}

/// 磁盘上把 `pkg` 列为非 optional normal 依赖的 crate 集合。
fn derived_consumers(pkg: &str) -> BTreeSet<String> {
    let crates_dir = workspace_root().join("crates");
    let entries = fs::read_dir(&crates_dir)
        .unwrap_or_else(|e| panic!("无法列举 {}: {e}", crates_dir.display()));
    let mut out = BTreeSet::new();
    for entry in entries {
        let entry = entry.unwrap_or_else(|e| panic!("read_dir 条目读取失败: {e}"));
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == pkg {
            continue;
        }
        let manifest = entry.path().join("Cargo.toml");
        if !manifest.is_file() {
            continue;
        }
        let Ok(text) = fs::read_to_string(&manifest) else {
            continue;
        };
        if declared_dep_names(&text).contains(pkg) {
            out.insert(name);
        }
    }
    out
}

#[test]
fn repo_wiki_lib_must_not_carry_stale_config_gated_claim() {
    let joined = joined_doc(REPO_WIKI_LIB);
    assert!(
        !joined.contains("生产装配零命中"),
        "crates/repo-wiki/src/lib.rs 仍写着 `config` 模块「生产装配零命中」—— \
         实况是 chimera-cli/src/config_mapping.rs 生产消费 WikiConfigParts / from_parts，\
         过期记述会让后续波次误判该面可自由改动"
    );
}

#[test]
fn repo_wiki_lib_must_not_claim_with_text_encoder_wired_to_l2() {
    let joined = joined_doc(REPO_WIKI_LIB);
    assert!(
        !(joined.contains("with_text_encoder") && joined.contains("接入 L2")),
        "crates/repo-wiki/src/lib.rs 同时出现 `with_text_encoder` 与「接入 L2」—— \
         该关联函数已随 ADR-362 依赖倒置移除（nmc-encoder 已降级 dev-dependencies），\
         同文件互斥记述必须消除"
    );
}

#[test]
fn repo_wiki_contract_headers_must_reference_existing_adrs() {
    assert_adrs_exist("crates/repo-wiki/src/lib.rs", REPO_WIKI_LIB);
    assert_adrs_exist("crates/repo-wiki/src/skills.rs", REPO_WIKI_SKILLS);
}

#[test]
fn gsoe_lib_must_not_cite_adr_330_as_subscription_ruling() {
    assert!(
        !GSOE_LIB.contains("ADR-330"),
        "crates/gsoe-evolution/src/lib.rs 仍以 ADR-330 作为 gsoe 事件订阅裁决依据 —— \
         ADR-330 是 L4 安全层重构（seccore 三死面删除 / Sandbox 接线 / formal_gate 实装），\
         文件内零 gsoe 订阅内容；实际裁决源须改为裁决该接线面的 ADR"
    );
}

#[test]
fn nmc_encoder_consumers_header_must_match_disk() {
    let declared = contract_field(NMC_LIB, "CONSUMERS");
    let disk = derived_consumers("nmc-encoder");
    let expected = if disk.is_empty() {
        "0 -".to_string()
    } else {
        format!(
            "{} {}",
            disk.len(),
            disk.iter().cloned().collect::<Vec<_>>().join(",")
        )
    };
    assert_eq!(
        declared, expected,
        "crates/nmc-encoder/src/lib.rs 的 CONSUMERS 与磁盘实况不符（权威裁决者 = \
         `py scripts/crate_contract.py --check`）"
    );
}

#[test]
fn gsoe_backend_header_must_match_disk() {
    let declared = contract_field(GSOE_LIB, "BACKEND");
    let manifest_path = workspace_root()
        .join("crates")
        .join("gsoe-evolution")
        .join("Cargo.toml");
    let manifest = fs::read_to_string(&manifest_path)
        .unwrap_or_else(|e| panic!("无法读取 {}: {e}", manifest_path.display()));
    assert!(
        declared_dep_names(&manifest).contains("rusqlite"),
        "复刻口径失效：gsoe-evolution 已不声明非 optional 的 rusqlite 依赖，\
         本断言只覆盖 `scripts/crate_contract.py::derive_backend` 判定链的第一分支，\
         须回到该脚本复核后再改本测试（不得删断言放行）"
    );
    assert_eq!(
        declared, "sqlite",
        "crates/gsoe-evolution/src/lib.rs 的 BACKEND 与磁盘判定不符 —— \
         `derive_backend` 的优先级是 sqlite > fs > memory > none，声明 rusqlite 即 sqlite"
    );
}
