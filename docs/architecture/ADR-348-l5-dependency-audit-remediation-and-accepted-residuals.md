# ADR-348: L5 依赖审计修复与剩余风险接受

- 状态：Accepted
- 日期：2026-11-28
- 决策键：DEC-L5-08（依赖安全收口）
- 关联：ADR-346、ADR-347、`.github/workflows/audit.yml`

## 背景

L5 深度重构进入 A14 全量验收时，`cargo audit --deny unmaintained --deny unsound` 报告 22 个漏洞和 5 个 denied warning。漏洞涉及 `libsqlite3-sys`、`quinn-proto`、`quinn-udp`、`rustls`、`rustls-webpki`、`url`、`webpki-roots` 与 `zip`；警告涉及 `anymap2`、`chrono`、`unsafe-libyaml`、`rustix`、`tokio` 和 yanked `chacha20`。

这些结果不能通过新增无理由 ignore 伪装为通过，也不能在本轮引入未经评估的依赖大版本迁移。

## 已执行的修复

工作区将 `rusqlite` 从 0.32 升至 0.41.1，随之使用 `libsqlite3-sys 0.39.1`（SQLite 3.54.1）。锁文件同步升级：

- `rustls 0.23.46`
- `rustls-webpki 0.103.16`
- `webpki-roots 1.0.10`
- `url 2.5.9`
- `quinn-proto 0.11.19`
- `quinn-udp 0.5.16`
- `tokio 1.54.1`
- `rustix 1.1.6`
- `chacha20 0.10.2`

升级后审计剩余 6 个 `zip` 漏洞和 3 个 unmaintained 警告。

## 剩余项证据

### zip 2.4.2（2026-11-29 已移除）

原依赖路径：

```text
nmc-encoder → mel_spec 0.4.0 → ndarray-npy 0.9.1 → zip 2.4.2
```

2026-11-29 将 `mel_spec` 升至 `0.5.0`。`cargo info mel_spec@0.5.0 --verbose`
确认其依赖为 `image/ndarray/realfft/rustfft`，不再依赖 `ndarray-npy`；
`cargo update -p mel_spec --precise 0.5.0` 同步移除 `zip 2.4.2`、`zopfli`
与 `ndarray-npy`。`cargo tree -i zip` 已无匹配包。

原涉及公告：RUSTSEC-2026-0367、0368、0369、0429、0545、0548；对应 6 个 ignore 已全部删除。

### unmaintained

- `chrono 0.4.45`：仓库直接依赖，当前无修复版本；替换为 `time` 属于跨 crate API 迁移，不在 L5 本轮范围。
- `anymap2 0.13.0`：经 `tract-nnef → liquid-core` 进入，当前无修复版本。
- `unsafe-libyaml 0.2.11`：经 `serde_yaml` 进入，当前无修复版本。

涉及公告：RUSTSEC-2026-0543、RUSTSEC-2026-0319、RUSTSEC-2024-0449。

2026-11-29 复审：`sad-chrono 0.5.2` 是 API 兼容的维护继任 fork，但迁移需同时处理 crate 名、特性与传递依赖，跨多个 L1–L10 消费者，风险不适合混入 L5 收口批次；保留精确 ignore，待独立 `time`/`sad-chrono` 迁移窗口。`anymap2 0.13.0` 与 `unsafe-libyaml 0.2.11` 仍为最新版，分别锁在 `tract-nnef→liquid-core` 与 `serde_yaml` 传递路径，继续精确 ignore。

## 决策

1. 保留现有 `--deny unmaintained --deny unsound`，不为上述剩余项关闭整类检查。
2. 在 `scripts/audit_cmd.toml`、`audit.yml` 与两份规则文档中仅保留 3 个精确 ignore；每条都在本 ADR 登记理由。zip 6 项已随升级删除。
3. 在 `3.1.0` 窗口前复核一次：
   - `mel_spec`/`ndarray-npy`/zip 风险链已于 2026-11-29 移除，不再保留 ignore；
   - 若 `chrono` 发布维护继任版本，制定分批迁移并移除对应 ignore；
   - 若 `anymap2`/`unsafe-libyaml` 上游移除，立即移除对应 ignore。
4. 在依赖路径或 Mel 音频实现发生变化时，提前复核是否重新引入 `ndarray-npy`/zip，不等待 `3.1.0`。

## 备选方案

- **继续让 audit 失败**：能暴露风险，但会阻塞所有发布，且没有可执行的修复路径。
- **vendoring `mel_spec` 并把 `ndarray-npy` 改为 dev-dependency**：可消除 zip，但引入 27 个第三方源文件和长期补丁维护成本，超出 L5 范围。
- **用 `--deny warnings` 或删除 deny**：会同时屏蔽真实安全漏洞，拒绝。

## 迁移与回滚

- 依赖升级通过 `Cargo.toml`/`Cargo.lock` 提交，API 兼容性由 workspace check/test/clippy 验证。
- 若升级引入回归，按具体依赖回退；不得回退已修复的安全漏洞后继续声称 audit 通过。
- 剩余 ignore 的移除是单向收紧，不需要代码回滚。

## 后果

- 安全审计恢复可执行并保持对新增漏洞/unsound 的阻塞能力。
- zip 风险链已通过上游升级消除；仅保留 3 个已确认无修复版本的 unmaintained 精确豁免，接受是显式、可审计、有复核窗口的，不是永久豁免。
