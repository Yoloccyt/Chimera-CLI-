# ADR-394 — 许可证口径统一为 Apache-2.0

- **状态**: ✅ Accepted（2026-12-17 登记；同日完成 manifest、镜像标签与文档口径同步）
- **架构层**: 不适用（仓库治理口径，非分层架构变更，不触及依赖铁律）
- **取代/关联**: 关闭 `docs/reports/DOC-AUDIT-FACTS_2026-09-20.md` 的**待裁决项 #22**（三选项：改 `LICENSE` 为 MIT / 改 manifest 为 `Apache-2.0` / 双许可并同步两处）；关联 `README.md` 的「许可证」条与 `docs/release/release_guide.md` 的「许可」行
- **编号说明**: 远端 `main` 现存最大编号为 ADR-324，但**在途分支（refactor/l8-parliament-round1 等）已把 ADR-325~ADR-393 用掉**；两批若都落 ADR-325，仓内会出现两个 ADR-325（文件名不同、编号相同），索引与编号唯一性纪律即被破坏 ⇒ 本 ADR 按跨分支预留取 **ADR-394**（不跳号：325~393 已被占用）。

## 1. Context

### 1.1 冲突事实（改前）

`LICENSE` 正文为 **Apache-2.0**（抬头 `Apache License / Version 2.0, January 2004`），
而 `Cargo.toml` 的 `workspace.package.license = "MIT"`；各 crate 经 `license.workspace = true` 继承，
镜像的 OCI `org.opencontainers.image.licenses` 标签按 2026-09-28 的订正又写成 `"MIT"`
⇒ **三处口径分裂**，`README.md` 曾以「已知待决事项」公开登记该冲突。

### 1.2 为什么选「改 manifest」而不是「改 LICENSE」

`LICENSE` 正文是**已生效的授权文本**，改写它等于对既有授权作追溯性变更；而 `Cargo.toml` 的字段是
**元数据声明**，与正文对齐不涉及授权行为。Apache-2.0 亦是 Rust 生态事实标准许可，与依赖树现状天然相容
（`deny.toml` 的 `[licenses].allow` 已含 `Apache-2.0`）。

## 2. Decision

统一为 **Apache-2.0**，manifest 为唯一权威源，其余各面作为派生投影同步：

| 面 | 载体 | 处置 |
|---|---|---|
| 许可证正文 | `LICENSE` | 不动（已是 Apache-2.0） |
| manifest | `Cargo.toml` `workspace.package.license` | `MIT` → `Apache-2.0`（各 crate 继承） |
| 镜像标签 | `Dockerfile` `org.opencontainers.image.licenses` | `"MIT"` → `"Apache-2.0"`（派生投影随 manifest 同步） |
| 文档口径 | `README.md` / `docs/release/release_guide.md` / 审计事实基线 | 待裁决项 #22 降级为已闭合 |

## 3. Consequences

- **正面**：三处口径统一；`cargo deny check licenses` 不受影响——`deny.toml` 白名单已含 `Apache-2.0`，
  且 `[licenses.private].ignore = false` 下工作区 crate 的许可证仍在允许集内。
- **代价**：本项目自此为 Apache-2.0，**不再是 MIT**；下游若按 MIT 假设复用本仓代码须自行复核。
- **不动**：`publish = false` 仍只写在根 `[package]`（`Cargo.toml` 包名 `chimera-e2e-tests`），
  误发布拦截问题不在本次裁决范围，仍按原台账跟进。
- **回滚**：单 commit 可 `git revert`，revert 后 manifest / 镜像标签 / 文档口径一并回到 MIT 状态，无数据面副作用。
