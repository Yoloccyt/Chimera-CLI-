use nexus_contracts::HarnessSpec;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::gate::{CiCoverage, CiGateError, CiGateResult};
use super::sandbox_exit::run_sandboxed_to_completion;

// ============================================================
// CandidateBinding — 候选与物化工作树的内容绑定
// ============================================================

/// 规范候选序列化的 SHA-256 摘要；私有字段防止伪造任意字符串。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecDigest(String);

impl SpecDigest {
    fn from_spec(spec: &HarnessSpec) -> Result<Self, CiGateError> {
        let canonical = toml::to_string(spec).map_err(|error| CiGateError::InvalidCandidate {
            reason: format!("候选 spec 无法规范化序列化: {error}"),
        })?;
        Ok(Self(hex_digest(canonical.as_bytes())))
    }

    /// 返回小写十六进制摘要，供审计记录使用。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 已物化工作树的内容修订；同时记录 HEAD 和受版本控制/未忽略文件指纹。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRevision {
    root: PathBuf,
    head: String,
    tree_digest: SpecDigest,
}

impl WorkspaceRevision {
    /// 返回工作树根目录。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 返回绑定时的 HEAD；非 Git 工作树使用 `ungit`。
    pub fn head(&self) -> &str {
        &self.head
    }
}

/// 把一次 CI 裁决绑定到具体候选和实际接受 cargo 检查的工作树。
#[derive(Debug, Clone)]
pub struct CandidateBinding {
    spec_digest: SpecDigest,
    // 目录必须存活到证据失效；产物内容校验使用 candidate_path。
    _candidate_artifact: Arc<tempfile::TempDir>,
    candidate_path: PathBuf,
    pub(super) workspace_revision: WorkspaceRevision,
    #[cfg(test)]
    workspace_guard: Option<Arc<tempfile::TempDir>>,
}

impl PartialEq for CandidateBinding {
    fn eq(&self, other: &Self) -> bool {
        self.spec_digest == other.spec_digest && self.workspace_revision == other.workspace_revision
    }
}

impl Eq for CandidateBinding {}

/// 只能由真实 CI 执行结果提取的候选通过证据。
///
/// # WHY 携带覆盖范围(ADR-359 D-1)
/// 候选 spec 只被物化到隔离目录,cargo 子进程跑的却是绑定修订上的**工作树** ⇒
/// 「cargo 绿」与「候选通过」是两件事。本证据显式携带二者之间的因果关系等级,
/// 使「这次到底查了候选没有」成为可判定的机器事实,而非文档措辞。
#[derive(Debug, Clone)]
pub struct CandidateCiEvidence {
    binding: CandidateBinding,
    /// 本证据所依据的 CI 结果与候选的因果关系等级。
    coverage: CiCoverage,
}

/// 覆盖范围不足 ⇒ 拒绝签发候选提升证据(ADR-359 D-1 fail-closed)。
///
/// WHY 在**证据构造口**拦而不是在门里拦:门只知道自己查了什么,不知道调用方
/// 会拿结果去做什么。证据是「可提升」的唯一载体,把闸门放在这里才能保证
/// 「与候选无关的结果永远到不了 active 指针切换」。
fn ensure_candidate_covered(coverage: CiCoverage) -> Result<(), CiGateError> {
    match coverage {
        CiCoverage::CandidateRelated => Ok(()),
        CiCoverage::CandidateUnrelated => Err(CiGateError::InvalidCandidate {
            reason:
                "CI 结果与候选无关(覆盖范围=候选无关)：候选未进入被测面，该结果不能作为候选提升证据"
                    .to_string(),
        }),
    }
}

impl CandidateCiEvidence {
    /// 从生产 CiGate 的结果提取证据；Mock/手工 passed 结果没有绑定，必须拒绝。
    pub fn from_ci_result(result: CiGateResult) -> Result<Self, CiGateError> {
        if !result.passed || !result.failures.is_empty() {
            return Err(CiGateError::InvalidCandidate {
                reason: "CI 未通过，不能作为候选提升证据".to_string(),
            });
        }
        ensure_candidate_covered(result.coverage)?;
        let binding = result
            .candidate_binding
            .ok_or_else(|| CiGateError::InvalidCandidate {
                reason: "CI 结果缺少真实候选绑定证据".to_string(),
            })?;
        Ok(Self {
            binding,
            coverage: result.coverage,
        })
    }

    /// AEGIS Critic 内部构造：以**本地物化的候选绑定** + CI 通过裁决生成证据。
    ///
    /// WHY 独立于 `from_ci_result`(D-19 证据链):Critic 在调用 gate 前已自行
    /// 物化绑定(`CandidateBinding::materialize`,真实隔离产物 + 工作树指纹),
    /// 且真实 `CargoCiGate` 在非 subprocess 档的 passed 结果**不携带**
    /// `candidate_binding`——若只认结果内嵌绑定,AEGIS 接受候选的证据链会
    /// 系统断裂。此处以本地绑定为准(二者本为同一对象),同样拒绝未通过/带
    /// 失败的裁决;绑定真实性由物化路径保证,不由调用方口头声明。
    pub(crate) fn from_materialized_binding(
        result: &CiGateResult,
        binding: CandidateBinding,
    ) -> Result<Self, CiGateError> {
        if !result.passed || !result.failures.is_empty() {
            return Err(CiGateError::InvalidCandidate {
                reason: "CI 未通过，不能作为候选提升证据".to_string(),
            });
        }
        ensure_candidate_covered(result.coverage)?;
        Ok(Self {
            binding,
            coverage: result.coverage,
        })
    }

    /// 本证据所依据的 CI 结果与候选的因果关系等级。
    ///
    /// WHY 暴露给调用方:登记/提升路径需要把「这次验证覆盖到了候选的哪一层」
    /// 落到审计面,而不是只留一个布尔值。
    pub fn coverage(&self) -> CiCoverage {
        self.coverage
    }

    /// 注册表单测使用已校验绑定，不启动嵌套 cargo；该入口不会编译进生产库。
    #[cfg(test)]
    pub(crate) async fn from_test_binding(
        spec: &HarnessSpec,
        binding: CandidateBinding,
    ) -> Result<Self, CiGateError> {
        binding.validate(spec).await?;
        Ok(Self {
            binding,
            // WHY:测试专用入口不经 CI,覆盖范围由「已校验绑定」承担;
            // 该入口不会编译进生产库,不参与生产证据链。
            coverage: CiCoverage::CandidateRelated,
        })
    }

    pub(crate) fn validate_for_promote(&self, spec: &HarnessSpec) -> Result<(), CiGateError> {
        self.binding.validate_bound_content(spec)
    }
}

impl CandidateBinding {
    /// 将候选规范 TOML 写入独立临时目录，并只捕获工作树自身指纹。
    pub async fn materialize(
        spec: &HarnessSpec,
        workspace_root: &Path,
    ) -> Result<Self, CiGateError> {
        let canonical = canonical_spec(spec)?;
        let spec_digest = SpecDigest::from_spec(spec)?;
        let root = workspace_root.to_path_buf();
        let (artifact, workspace_revision) = tokio::join!(
            tokio::task::spawn_blocking(move || materialize_artifact(&canonical)),
            tokio::task::spawn_blocking(move || WorkspaceRevision::capture(&root)),
        );
        let (artifact, candidate_path) =
            artifact.map_err(|error| CiGateError::SubprocessUnavailable {
                reason: format!("候选物化任务失败: {error}"),
            })??;
        let workspace_revision =
            workspace_revision.map_err(|error| CiGateError::SubprocessUnavailable {
                reason: format!("工作树指纹任务失败: {error}"),
            })??;
        Ok(Self {
            spec_digest,
            _candidate_artifact: Arc::new(artifact),
            candidate_path,
            workspace_revision,
            #[cfg(test)]
            workspace_guard: None,
        })
    }

    /// 测试证据持有工作树守卫，避免 set/promote 之间临时目录被提前删除。
    #[cfg(test)]
    pub(crate) async fn materialize_for_test(
        spec: &HarnessSpec,
        workspace: Arc<tempfile::TempDir>,
    ) -> Result<Self, CiGateError> {
        let mut binding = Self::materialize(spec, workspace.path()).await?;
        binding.workspace_guard = Some(workspace);
        Ok(binding)
    }

    /// 捕获绑定的兼容入口；与 materialize 一样不写入工作树。
    pub async fn capture(spec: &HarnessSpec, workspace_root: &Path) -> Result<Self, CiGateError> {
        Self::materialize(spec, workspace_root).await
    }

    /// 返回隔离候选产物路径，供审计与测试核验。
    pub fn candidate_artifact(&self) -> &Path {
        &self.candidate_path
    }

    /// 返回候选摘要。
    pub fn spec_digest(&self) -> &SpecDigest {
        &self.spec_digest
    }

    /// 返回物化工作树修订。
    pub fn workspace_revision(&self) -> &WorkspaceRevision {
        &self.workspace_revision
    }

    pub(super) async fn validate(&self, spec: &HarnessSpec) -> Result<(), CiGateError> {
        let bound = self.clone();
        let spec = spec.clone();
        tokio::task::spawn_blocking(move || bound.validate_bound_content(&spec))
            .await
            .map_err(|error| CiGateError::SubprocessUnavailable {
                reason: format!("候选绑定复核任务失败: {error}"),
            })??;
        Ok(())
    }

    fn validate_bound_content(&self, spec: &HarnessSpec) -> Result<(), CiGateError> {
        let canonical = canonical_spec(spec)?;
        if SpecDigest::from_spec(spec)? != self.spec_digest {
            return Err(CiGateError::CandidateBindingMismatch {
                reason: "候选 spec 摘要与绑定不一致".to_string(),
            });
        }
        let artifact = std::fs::read(self.candidate_artifact()).map_err(|error| {
            CiGateError::CandidateBindingMismatch {
                reason: format!("候选产物不可读取: {error}"),
            }
        })?;
        if artifact != canonical.as_bytes() {
            return Err(CiGateError::CandidateBindingMismatch {
                reason: "隔离候选产物内容已偏离绑定".to_string(),
            });
        }
        if WorkspaceRevision::capture(&self.workspace_revision.root)? != self.workspace_revision {
            return Err(CiGateError::CandidateBindingMismatch {
                reason: "工作树内容或 HEAD 已偏离绑定".to_string(),
            });
        }
        Ok(())
    }
}

fn canonical_spec(spec: &HarnessSpec) -> Result<String, CiGateError> {
    let canonical = toml::to_string(spec).map_err(|error| CiGateError::InvalidCandidate {
        reason: format!("候选 spec 无法规范化序列化: {error}"),
    })?;
    if canonical.len() > crate::spec_loader::MAX_SPEC_BYTES {
        return Err(CiGateError::InvalidCandidate {
            reason: format!(
                "候选规范序列化超过 {} 字节预算: {}",
                crate::spec_loader::MAX_SPEC_BYTES,
                canonical.len()
            ),
        });
    }
    Ok(canonical)
}

fn materialize_artifact(canonical: &str) -> Result<(tempfile::TempDir, PathBuf), CiGateError> {
    let directory = tempfile::Builder::new()
        .prefix("chimera-candidate-")
        .tempdir_in(std::env::temp_dir())
        .map_err(|error| CiGateError::SubprocessUnavailable {
            reason: format!("创建隔离候选目录失败: {error}"),
        })?;
    let candidate_path = directory.path().join("candidate.toml");
    std::fs::write(&candidate_path, canonical.as_bytes()).map_err(|error| {
        CiGateError::SubprocessUnavailable {
            reason: format!("物化候选 spec 失败: {error}"),
        }
    })?;
    Ok((directory, candidate_path))
}

fn hex_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl WorkspaceRevision {
    fn capture(root: &Path) -> Result<Self, CiGateError> {
        let root =
            std::fs::canonicalize(root).map_err(|error| CiGateError::SubprocessUnavailable {
                reason: format!("解析工作树根目录 {} 失败: {error}", root.display()),
            })?;
        // W-V8 Phase 3b(Q5):经**执行级沙箱**执行(`cwd = root`,`SandboxStdio::Piped`)。
        // 策略拒绝 / 策略退化 / 沙箱不可用 ⇒ **显式失败**(`?` 上抛),不再静默降级为
        // "ungit"(那会削弱候选绑定的 HEAD 证据链)。
        // `git` **本身**执行失败(启动失败 / exit≠0)的既有 fail-open 行为逐字保留:
        // `run_sandboxed_to_completion` 对启动失败返回 `Ok(None)`、对非零退出返回
        // `Ok(Some(output))`,二者都落到 `filter(success)` 之后的 "ungit"。
        let head = run_sandboxed_to_completion("git", &["rev-parse", "HEAD"], &root)?
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
            .unwrap_or_else(|| "ungit".to_string());
        let files = workspace_files(&root)?;
        let mut hasher = Sha256::new();
        for relative in files {
            hasher.update(relative.as_os_str().to_string_lossy().as_bytes());
            hasher.update([0]);
            let mut file = std::fs::File::open(root.join(&relative)).map_err(|error| {
                CiGateError::SubprocessUnavailable {
                    reason: format!("读取工作树文件 {} 失败: {error}", relative.display()),
                }
            })?;
            let mut buffer = [0_u8; 16 * 1024];
            loop {
                let count =
                    file.read(&mut buffer)
                        .map_err(|error| CiGateError::SubprocessUnavailable {
                            reason: format!("读取工作树文件 {} 失败: {error}", relative.display()),
                        })?;
                if count == 0 {
                    break;
                }
                hasher.update(&buffer[..count]);
            }
            hasher.update([0]);
        }
        Ok(Self {
            root,
            head,
            tree_digest: SpecDigest(hex_digest(&hasher.finalize())),
        })
    }
}

fn workspace_files(root: &Path) -> Result<Vec<PathBuf>, CiGateError> {
    // 临时目录可能位于某个 Git 仓库内部；git ls-files 会向上发现父仓库，
    // 从而把调用方目录误判为已跟踪并静默丢弃其中的文件。
    if !root.join(".git").exists() {
        let mut files = Vec::new();
        collect_workspace_files(root, root, &mut files)?;
        files.sort();
        return Ok(files);
    }
    // W-V8 Phase 3b(Q5):经**执行级沙箱**执行(`cwd = root`,`SandboxStdio::Piped`)。
    // 策略拒绝 / 策略退化 / 沙箱不可用 ⇒ **显式失败**(`?` 上抛),不再静默回落到
    // `collect_workspace_files`。
    // `git` **本身**执行失败(启动失败 / exit≠0)的既有回落行为逐字保留;原始字节
    // NUL 切分(`output.stdout.split(|byte| *byte == 0)`)不受影响 —— 沙箱句柄给的是
    // raw bytes(不得改用 `String` 解码,否则 NUL 分隔被破坏)。
    if let Some(output) = run_sandboxed_to_completion(
        "git",
        &[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ],
        root,
    )? {
        if output.status.success() {
            let mut files: Vec<PathBuf> = output
                .stdout
                .split(|byte| *byte == 0)
                .filter(|bytes| !bytes.is_empty())
                .map(|bytes| {
                    path_from_git_output(bytes)
                        .map_err(|reason| CiGateError::SubprocessUnavailable { reason })
                })
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .filter(|relative| root.join(relative).is_file())
                .collect();
            files.sort();
            files.dedup();
            return Ok(files);
        }
    }
    let mut files = Vec::new();
    collect_workspace_files(root, root, &mut files)?;
    files.sort();
    Ok(files)
}

fn path_from_git_output(bytes: &[u8]) -> Result<PathBuf, String> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec())))
    }
    #[cfg(windows)]
    {
        let path = String::from_utf8(bytes.to_vec())
            .map_err(|error| format!("Git 工作树路径不是合法 UTF-8: {error}"))?;
        Ok(PathBuf::from(path))
    }
}

fn collect_workspace_files(
    root: &Path,
    directory: &Path,
    files: &mut Vec<PathBuf>,
) -> Result<(), CiGateError> {
    for entry in
        std::fs::read_dir(directory).map_err(|error| CiGateError::SubprocessUnavailable {
            reason: format!("枚举工作树 {} 失败: {error}", directory.display()),
        })?
    {
        let entry = entry.map_err(|error| CiGateError::SubprocessUnavailable {
            reason: format!("枚举工作树条目失败: {error}"),
        })?;
        let path = entry.path();
        let name = entry.file_name();
        if name == ".git" || name == "target" {
            continue;
        }
        let kind = entry
            .file_type()
            .map_err(|error| CiGateError::SubprocessUnavailable {
                reason: format!("读取工作树条目类型失败: {error}"),
            })?;
        if kind.is_dir() {
            collect_workspace_files(root, &path, files)?;
        } else if kind.is_file() {
            files.push(
                path.strip_prefix(root)
                    .map_err(|error| CiGateError::SubprocessUnavailable {
                        reason: format!("计算工作树相对路径失败: {error}"),
                    })?
                    .to_path_buf(),
            );
        }
    }
    Ok(())
}

// ============================================================
// 单元测试(P5.2.1)
// ============================================================

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::ci_gate::gate::{CargoCiGate, CiGate};
    use crate::ci_gate::inv9::DelegationEdge;
    use crate::ci_gate::materialize::test_support::make_candidate_with_edges;

    // ============================================================
    // A5: candidate binding 与子进程回收
    // ============================================================

    #[tokio::test]
    async fn test_a5_different_candidates_produce_different_inv9_verdicts() {
        let dag = make_candidate_with_edges(&[DelegationEdge::new("a", "b")]);
        let cyclic = make_candidate_with_edges(&[
            DelegationEdge::new("a", "b"),
            DelegationEdge::new("b", "a"),
        ]);
        let dag_workspace = tempfile::tempdir().unwrap();
        let cyclic_workspace = tempfile::tempdir().unwrap();
        let dag_binding = CandidateBinding::materialize(&dag, dag_workspace.path())
            .await
            .unwrap();
        let cyclic_binding = CandidateBinding::materialize(&cyclic, cyclic_workspace.path())
            .await
            .unwrap();
        let gate = CargoCiGate::new().with_subprocess_enabled(false);

        let dag_result = gate.execute(&dag, &dag_binding).await.unwrap();
        let cyclic_result = gate.execute(&cyclic, &cyclic_binding).await.unwrap();
        assert!(dag_result.passed);
        assert!(!cyclic_result.passed);
        assert!(cyclic_result.has_inv9_violation());
    }

    #[tokio::test]
    async fn test_a5_rejects_candidate_digest_mismatch() {
        let bound = make_candidate_with_edges(&[]);
        let mut changed = bound.clone();
        changed.meta.version = 2;
        let workspace = tempfile::tempdir().unwrap();
        let binding = CandidateBinding::materialize(&bound, workspace.path())
            .await
            .unwrap();
        let gate = CargoCiGate::new().with_subprocess_enabled(false);

        let error = gate.execute(&changed, &binding).await.unwrap_err();
        assert!(matches!(
            error,
            CiGateError::CandidateBindingMismatch { .. }
        ));
    }

    #[tokio::test]
    async fn test_a5_rejects_materialized_workspace_change() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source.rs");
        std::fs::write(&source, "fn source() {}").unwrap();
        let spec = make_candidate_with_edges(&[]);
        std::fs::write(
            workspace.path().join("candidate.toml"),
            toml::to_string(&spec).unwrap(),
        )
        .unwrap();
        let binding = CandidateBinding::capture(&spec, workspace.path())
            .await
            .unwrap();
        std::fs::write(&source, "fn source() { /* changed */ }").unwrap();
        let gate = CargoCiGate::new().with_subprocess_enabled(false);

        let error = gate.execute(&spec, &binding).await.unwrap_err();
        assert!(matches!(
            error,
            CiGateError::CandidateBindingMismatch { .. }
        ));
    }

    #[test]
    fn test_a8_workspace_revision_detects_content_drift() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source.rs");
        std::fs::write(&source, "fn source() {}").unwrap();
        let before = WorkspaceRevision::capture(workspace.path()).unwrap();
        std::fs::write(&source, "fn source() { /* changed */ }").unwrap();
        let after = WorkspaceRevision::capture(workspace.path()).unwrap();
        assert_ne!(before, after, "工作树内容漂移必须改变指纹");
    }

    #[tokio::test]
    async fn test_a8_materialization_does_not_pollute_workspace() {
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join("source.rs"), "fn source() {}").unwrap();
        let before = workspace_entries(workspace.path());
        let spec = make_candidate_with_edges(&[]);
        let binding = CandidateBinding::materialize(&spec, workspace.path())
            .await
            .unwrap();

        assert_eq!(workspace_entries(workspace.path()), before);
        assert!(!binding.candidate_artifact().starts_with(workspace.path()));
        assert_eq!(
            std::fs::read(binding.candidate_artifact()).unwrap(),
            toml::to_string(&spec).unwrap().as_bytes()
        );
    }

    fn workspace_entries(root: &Path) -> Vec<String> {
        let mut entries: Vec<String> = std::fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        entries
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
pub(crate) mod test_support {
    use nexus_contracts::{HarnessMeta, HarnessSpec, RetryPolicy};

    use super::CandidateBinding;
    use crate::ci_gate::inv9::DelegationEdge;

    pub(crate) async fn bind_materialized(
        spec: &HarnessSpec,
    ) -> (tempfile::TempDir, CandidateBinding) {
        let workspace = tempfile::tempdir().unwrap();
        let binding = CandidateBinding::materialize(spec, workspace.path())
            .await
            .unwrap();
        (workspace, binding)
    }

    /// 构造最小合法 spec 用于测试
    pub(crate) fn make_test_spec() -> HarnessSpec {
        HarnessSpec {
            meta: HarnessMeta {
                name: "test-spec".to_string(),
                version: 1,
                immutable: false,
                parent: None,
                task_type: None,
            },
            contracts: vec![],
            hops: vec![],
            retry: RetryPolicy::default(),
            auxiliary: None,
        }
    }

    pub(crate) fn make_candidate_with_edges(edges: &[DelegationEdge]) -> HarnessSpec {
        let mut spec = make_test_spec();
        let edge_values: Vec<toml::Value> = edges
            .iter()
            .map(|edge| {
                toml::Value::Table(toml::map::Map::from_iter([
                    ("from".to_string(), toml::Value::String(edge.from.clone())),
                    ("to".to_string(), toml::Value::String(edge.to.clone())),
                ]))
            })
            .collect();
        let mut auxiliary = toml::map::Map::new();
        auxiliary.insert(
            "acceptance_gates".to_string(),
            toml::Value::Array(
                nexus_contracts::REQUIRED_ACCEPTANCE_GATES
                    .iter()
                    .map(|gate| toml::Value::String((*gate).to_string()))
                    .collect(),
            ),
        );
        auxiliary.insert(
            "delegation_edges".to_string(),
            toml::Value::Array(edge_values),
        );
        spec.auxiliary = Some(toml::to_string(&toml::Value::Table(auxiliary)).unwrap());
        spec
    }
}
