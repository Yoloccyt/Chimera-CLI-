#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::Path;
use std::process::Command;

use chimera_cli::{Cli, Commands};
use clap::Parser;
use proptest::prelude::*;
use repo_wiki::{WikiEntry, WikiGenerator, WikiStore};

fn run_wiki(db_path: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_chimera"))
        .arg("wiki")
        .args(args)
        .env("CHIMERA_REPO_WIKI__DB_PATH", db_path)
        .output()
        .expect("执行 chimera wiki 失败")
}

#[tokio::test]
async fn skills_query_loads_real_bodies_and_records_lifecycle_outcome() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("wiki.db");
    let store = WikiStore::open(&db_path).expect("打开 WikiStore 失败");
    let generator = WikiGenerator::new();
    let description = "Rust 异步任务取消与资源清理";
    let embedding = generator.embed(description);
    store
        .insert(WikiEntry {
            entry_id: "skill-cancel".into(),
            title: "取消与清理".into(),
            content: "fn cleanup() { /* 真实技能正文 */ }".into(),
            tags: vec!["skill".into(), "rust".into()],
            embedding,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            temporal_meta: None,
        })
        .await
        .expect("写入技能条目失败");
    drop(store);

    let output = run_wiki(
        &db_path,
        &[
            "--skills",
            description,
            "--limit",
            "2",
            "--full-load",
            "1",
            "--skill-outcome",
            "success",
            "--json",
        ],
    );
    assert!(
        output.status.success(),
        "skills 查询应成功: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("skill-cancel"));
    assert!(stdout.contains("真实技能正文"));
    assert!(stdout.contains("Active"));
}

proptest! {
    #[test]
    fn wiki_skills_cli_accepts_bounded_inputs(
        query in ".{0,64}",
        limit in 0usize..32,
        full_load in 0usize..32,
    ) {
        let limit_arg = limit.to_string();
        let full_load_arg = full_load.to_string();
        let cli = Cli::try_parse_from([
            "chimera",
            "wiki",
            "--skills",
            &query,
            "--limit",
            &limit_arg,
            "--full-load",
            &full_load_arg,
        ])
        .expect("有界技能查询参数应可解析");
        let parsed = match cli.command {
            Some(Commands::Wiki { limit, full_load, .. }) => (limit, full_load),
            other => panic!("应为 Wiki 命令,实际: {other:?}"),
        };
        prop_assert_eq!(parsed, (limit, full_load));
    }
}
