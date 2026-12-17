//! KnowledgePorts 生产可达性守卫：出现真实消费者前必须保持 GATED。

#![forbid(unsafe_code)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};

fn collect_rust_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("读取 src 目录失败") {
        let entry = entry.expect("读取 src 目录项失败");
        let path = entry.path();
        if path.is_dir() {
            collect_rust_files(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
}

#[test]
fn knowledge_ports_remain_gated_until_a_production_consumer_is_registered() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rust_files(&src, &mut files);

    let mut violations = Vec::new();
    for path in files {
        let relative = path.strip_prefix(&src).expect("src 路径前缀");
        if relative == Path::new("knowledge_ports.rs") {
            continue;
        }
        let source = fs::read_to_string(&path).expect("读取 Rust 源文件失败");
        for needle in ["KnowledgePorts", "default_wiki_retriever", "wiki_retriever"] {
            if source.contains(needle) {
                violations.push(format!("{}: {needle}", relative.display()));
            }
        }
    }

    let lib = fs::read_to_string(src.join("lib.rs")).expect("读取 lib.rs 失败");
    assert!(lib.contains("pub mod knowledge_ports;"), "模块声明必须保留");
    assert!(!lib.contains("KnowledgePorts"), "lib.rs 不得构造知识端口");
    assert!(
        violations.is_empty(),
        "KnowledgePorts 已出现生产消费者；请同步更新 LIVE/GATED 文档与可达性裁决：\n{}",
        violations.join("\n")
    );
}
