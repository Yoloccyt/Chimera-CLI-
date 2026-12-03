// Composition Root Omega-Learner Test - Phase 1 Validation
// Purpose: Validate omega-learner can be assembled when --features r2_unfreeze is enabled
// Date: 2026-09-18
// 2026-09-20 架构减法批次修复:未闭合字符串语法错误 + 绝对路径改 CARGO_MANIFEST_DIR
// (CI 跨平台可移植,仓库根 = 本 package 根)

/// 仓库根目录(test target 位于根 package tests/ 下,manifest 目录即仓库根)
fn repo_root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    /// TC-1: Verify omega-learner dependency declared in chimera-cli/Cargo.toml
    #[test]
    fn test_omega_learner_dependency_declared() {
        let cargo_toml =
            std::fs::read_to_string(super::repo_root().join("crates/chimera-cli/Cargo.toml"))
                .expect("Failed to read chimera-cli/Cargo.toml");

        // Verify omega-learner is declared as optional dependency
        assert!(
            cargo_toml.contains("omega-learner = { workspace = true, optional = true }"),
            "omega-learner should be declared as optional dependency in chimera-cli/Cargo.toml"
        );
    }

    /// TC-2: Verify r2_unfreeze feature includes omega-learner
    ///
    /// WHY 逐元素断言而非精确子串（2026-12-03 L5 波次收口修订）：
    /// 原断言要求 `r2_unfreeze` 列表**恰好**等于两个元素
    /// (`r2_unfreeze = ["dep:decay-engine", "dep:omega-learner"]`)，是脆弱断言 ——
    /// x-23 Task 10（提交 `628405fb`）为激活 GSOE 进化评估 handler 合法追加了
    /// 第三个元素 `gsoe-evolution/r2_unfreeze`，扩展本身是正确的能力接线，
    /// 但精确串匹配把「feature 列表扩容」判成红 ⇒ 该断言对合法演进不鲁棒，
    /// 且它拦下的不是缺陷而是能力。
    /// 修订为「逐元素断言」：分别确认 `dep:decay-engine` 与 `dep:omega-learner`
    /// 均在 `r2_unfreeze` 的元素集合内 —— 语义（两个依赖都被 R2 解冻门激活）
    /// 不变，但对列表扩容鲁棒；后续 Task 再追加元素无需改此断言。
    /// 契约语义未被削弱：任一元素缺失仍必红。
    #[test]
    fn test_r2_unfreeze_feature_includes_omega_learner() {
        let cargo_toml =
            std::fs::read_to_string(super::repo_root().join("crates/chimera-cli/Cargo.toml"))
                .expect("Failed to read chimera-cli/Cargo.toml");

        // 定位 r2_unfreeze feature 行（该 feature 为单行数组字面量）
        let feature_line = cargo_toml
            .lines()
            .find(|l| l.trim_start().starts_with("r2_unfreeze = ["))
            .unwrap_or_else(|| {
                panic!(
                    "r2_unfreeze feature not found in chimera-cli/Cargo.toml:\n{cargo_toml}"
                )
            });

        // 逐元素断言：两个必需依赖都必须被 R2 解冻门激活
        for required in ["dep:decay-engine", "dep:omega-learner"] {
            assert!(
                feature_line.contains(&format!("\"{required}\"")),
                "r2_unfreeze feature should include {required}; actual line: {feature_line}"
            );
        }
    }

    /// TC-3: Verify composition.rs has conditional omega-learner injection
    #[test]
    fn test_composition_rs_has_conditional_injection() {
        let composition_rs = std::fs::read_to_string(
            super::repo_root().join("crates/chimera-cli/src/composition.rs"),
        )
        .expect("Failed to read composition.rs");

        // Verify #[cfg(feature = "r2_unfreeze")] guard exists
        assert!(
            composition_rs.contains("#[cfg(feature = \"r2_unfreeze\")]"),
            "composition.rs should have #[cfg(feature = \"r2_unfreeze\")] guards"
        );

        // Verify EvolutionOrchestrator is conditionally assembled
        assert!(
            composition_rs.contains("evolution_orchestrator"),
            "composition.rs should assemble evolution_orchestrator under r2_unfreeze feature"
        );
    }

    /// TC-4: Run cargo check with r2_unfreeze feature (should compile or show expected API errors)
    #[test]
    fn test_cargo_check_with_r2_unfreeze_feature() {
        let output = Command::new("cargo")
            .args(["check", "-p", "chimera-cli", "--features", "r2_unfreeze"])
            .current_dir(super::repo_root())
            .output()
            .expect("Failed to execute cargo check");

        let stderr = String::from_utf8_lossy(&output.stderr);

        // Note: This test acknowledges that API may not be fully defined yet
        // The key validation is that the feature flag works and dependencies are resolved
        if !output.status.success() {
            // If compilation fails, verify it's due to expected API issues, not dependency resolution
            // rustc E0463 实际措辞为 "can't find crate for `omega-learner`"
            assert!(
                !stderr.contains("can't find crate for `omega-learner`")
                    && !stderr.contains("can't find module `omega_learner`"),
                "omega-learner crate should be resolvable. Compilation error:\n{}",
                stderr
            );

            // Accept known API errors as expected during Phase 1
            if stderr.contains("no method named `collect_results`")
                || stderr.contains("no associated function or constant named `default`")
            {
                eprintln!(
                    "Expected API error detected (to be fixed in Phase 2): {}",
                    stderr
                );
            } else {
                panic!("Unexpected compilation error: {}", stderr);
            }
        }
    }

    /// TC-5: Verify omega-learner is reachable from production graph after fix
    ///
    /// WHY Windows-gated: this case shells out to `check_crate_reachability.ps1`, which is
    /// the *local* twin of the reachability gate. CI judges reachability through the `.sh`
    /// twin (ci.yml step "Crate reachability", G-09) on `ubuntu-latest`, where neither the
    /// `powershell` binary nor a `.ps1` interpreter exists — `Command::output()` then fails
    /// to spawn and the `.expect` below panics, turning a green local run into a red merge
    /// gate. Same two-twin arrangement as `check_dependency_rules.{sh,ps1}`: the `.ps1`
    /// stays a Windows affordance, the judgement itself is not lost (G-09 covers it).
    /// `Command` stays imported-and-used by TC-4/TC-6, so gating this case cannot leave an
    /// unused import on Unix (`clippy -D warnings` would otherwise go red).
    #[cfg(windows)]
    #[test]
    fn test_omega_learner_reachable_after_fix() {
        let output = Command::new("powershell")
            .args([
                "-NoProfile",
                "-File",
                "scripts/check_crate_reachability.ps1",
            ])
            .current_dir(super::repo_root())
            .output()
            .expect("Failed to execute reachability check");

        let stdout = String::from_utf8_lossy(&output.stdout);

        // Verify no new_gaps reported for omega-learner
        assert!(
            !stdout.contains("[GAP-R] omega-learner"),
            "omega-learner should not be reported as unreachable after Cargo.toml fix. Output:\n{}",
            stdout
        );

        // Verify script exits successfully
        assert!(
            output.status.success(),
            "check_crate_reachability.ps1 should exit with code 0. Output:\n{}",
            stdout
        );
    }

    /// TC-6: Verify omega-learner appears in cargo tree
    #[test]
    fn test_omega_learner_in_cargo_tree() {
        let output = Command::new("cargo")
            .args(["tree", "-p", "omega-learner", "--edges", "normal"])
            .current_dir(super::repo_root())
            .output()
            .expect("Failed to execute cargo tree");

        assert!(
            output.status.success(),
            "cargo tree -p omega-learner should succeed"
        );

        let stdout = String::from_utf8_lossy(&output.stdout);

        // Verify omega-learner appears in output
        assert!(
            stdout.contains("omega-learner"),
            "omega-learner should appear in cargo tree output. Output:\n{}",
            stdout
        );
    }
}
