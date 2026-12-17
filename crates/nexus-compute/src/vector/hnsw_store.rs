//! 通用 HNSW 向量存储 — 生产路径(10K-100K entry 规模)。
//!
//! 对应架构层:L1 Core（L0-B 核心基础面）
//! 对应任务:A2 — 自 repo-wiki 迁入，实现与 Wiki 配置/错误解耦
//!
//! # 核心职责
//!
//! 实现 [`VectorStore`] + [`VectorStoreExt`]，使用 `hnsw_rs` 提供余弦距离
//! 近似最近邻检索。向量元素全程为 `f32`，外部字符串 ID 与 hnsw_rs 的
//! `usize` DataId 通过双向映射关联。
//!
//! # 并发与删除
//!
//! 图、映射、墓碑、DataId 分配器和 generation 由单一 `RwLock` 保护。
//! UPSERT/remove 在单个写锁内提交；检索与 compact 使用 Arc 快照，搜索和
//! 建图期间不持状态锁。hnsw_rs 不支持真实删除，因此 remove/upsert 旧节点
//! 采用墓碑，compact 重建图后清除墓碑。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

use hnsw_rs::hnsw::Hnsw;
use hnsw_rs::prelude::DistCosine;
use nexus_contracts::util::cosine_similarity_slices;
use nexus_contracts::{VectorBackend, VectorHit, VectorStore, VectorStoreExt, VectorStoreStats};
use thiserror::Error;

/// 通用 HNSW 存储错误，不依赖任何上层业务错误类型。
#[derive(Debug, Error)]
pub enum VectorError {
    /// 向量维度与存储配置不一致。
    #[error("dimension mismatch: expected {expected}, got {actual}")]
    DimensionMismatch {
        /// 构造存储时配置的维度。
        expected: usize,
        /// 实际传入的向量维度。
        actual: usize,
    },

    /// 批量插入中的某个条目维度不匹配；批次在写入前已整体拒绝。
    #[error("batch entry '{entry_id}' dimension mismatch: expected {expected}, got {actual}")]
    BatchDimensionMismatch {
        /// 触发错误的条目 ID。
        entry_id: String,
        /// 构造存储时配置的维度。
        expected: usize,
        /// 实际传入的向量维度。
        actual: usize,
    },

    /// 向量含 NaN 或无穷值，无法进入 HNSW 索引或参与距离计算。
    #[error("non-finite value in vector for {subject}")]
    NonFiniteVector {
        /// 条目 ID 或查询标识。
        subject: String,
    },

    /// compact 的有限重试窗口内 generation 持续变化，快照无法安全安装。
    #[error("compact snapshot became stale after {attempts} attempts")]
    StaleSnapshot {
        /// 已尝试的 snapshot→build→CAS 轮数。
        attempts: usize,
    },

    /// 状态锁中毒，通常由持锁线程 panic 导致。
    #[error("rwlock poisoned: {0}")]
    RwLockPoisoned(String),

    /// 阻塞线程池检索任务被取消或 panic。
    #[error("spawn_blocking join error: {0}")]
    BlockingJoin(#[from] tokio::task::JoinError),
}

/// HNSW 构造参数的只读来源。
///
/// 该契约让 `HnswStore::with_config` 保持现有 `&HnswConfig` 调用形态，
/// 同时允许 repo-wiki 在边界适配自己的配置类型，避免 L0-B 反向依赖 L5。
pub trait HnswConfigSource {
    /// 每层最大连接数（M 参数）。
    fn max_nb_connection(&self) -> usize;
    /// 预分配容量提示（非硬性限制）。
    fn max_elements(&self) -> usize;
    /// 最大层级。
    fn max_layer(&self) -> usize;
    /// 构建时 ef 参数。
    fn ef_construction(&self) -> usize;
    /// 搜索时 ef 参数；`None` 表示按索引规模自适应。
    fn ef_search(&self) -> Option<usize>;
}

/// 默认向量维度 — 与 CLV(Context Latent Vector)512-dim 对齐。
const DEFAULT_DIM: usize = 512;
/// HNSW 每层最大连接数（M 参数）。
const DEFAULT_MAX_NB_CONNECTION: usize = 16;
/// HNSW 预分配容量提示。
const DEFAULT_MAX_ELEMENTS: usize = 10_000;
/// HNSW 最大层级。
const DEFAULT_MAX_LAYER: usize = 16;
/// HNSW 构建时 ef 参数。
const DEFAULT_EF_CONSTRUCTION: usize = 200;
/// 小规模索引及自适应模式初始档位的搜索 ef。
const DEFAULT_EF_SEARCH: usize = 50;
/// 墓碑过补偿因子。
const TOMBSTONE_OVERFETCH_FACTOR: usize = 2;

/// HNSW 向量存储 — 通用生产实现。
///
/// # 示例
///
/// ```
/// use nexus_compute::HnswStore;
/// use nexus_contracts::{VectorBackend, VectorStore, VectorStoreExt};
///
/// let store = HnswStore::with_dim(3);
/// store.upsert("entry-1", &[1.0, 0.0, 0.0], ()).unwrap();
/// let results = store.top_k(&[1.0, 0.0, 0.0], 1, "").unwrap();
/// assert_eq!(results[0].id, "entry-1");
/// assert_eq!(store.backend(), VectorBackend::Hnsw);
/// ```
pub struct HnswStore {
    /// 唯一可变状态锁；复合操作不得分解为多个独立锁。
    state: Arc<RwLock<HnswState>>,
    /// 所有 upsert/query 向量必须匹配的维度。
    dim: usize,
    /// `None` 为自适应 ef，`Some(n)` 为用户显式配置。
    ef_search: Option<usize>,
    /// compact 与重建复用的构造参数。
    build_params: HnswConfigSnapshot,
}

/// 单一锁保护的 HNSW 运行时状态。
struct HnswState {
    hnsw: Arc<Hnsw<'static, f32, DistCosine>>,
    entries: Arc<HashMap<usize, (String, Vec<f32>)>>,
    id_to_dataid: Arc<HashMap<String, usize>>,
    tombstones: Arc<HashSet<usize>>,
    next_dataid: usize,
    generation: usize,
}

/// 检索快照：元数据采用写时复制，搜索期间释放状态锁。
#[derive(Clone)]
struct HnswSearchSnapshot {
    hnsw: Arc<Hnsw<'static, f32, DistCosine>>,
    entries: Arc<HashMap<usize, (String, Vec<f32>)>>,
    tombstones: Arc<HashSet<usize>>,
}

/// HNSW 构造参数快照，用于诊断与验证 compact 未丢失自定义参数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HnswConfigSnapshot {
    /// 每层最大连接数（M 参数）。
    pub max_nb_connection: usize,
    /// 预分配容量提示。
    pub max_elements: usize,
    /// 最大层级。
    pub max_layer: usize,
    /// 构建时 ef 参数。
    pub ef_construction: usize,
    /// 搜索时 ef 参数；`None` 表示自适应。
    pub ef_search: Option<usize>,
}

impl HnswStore {
    /// 创建指定维度的存储，使用默认参数与自适应搜索 ef。
    pub fn with_dim(dim: usize) -> Self {
        Self::with_params_opt(
            dim,
            DEFAULT_MAX_NB_CONNECTION,
            DEFAULT_MAX_ELEMENTS,
            DEFAULT_MAX_LAYER,
            DEFAULT_EF_CONSTRUCTION,
            None,
        )
    }

    /// 创建自定义参数的存储；`ef_search` 为显式固定值。
    #[allow(clippy::too_many_arguments)]
    pub fn with_params(
        dim: usize,
        max_nb_connection: usize,
        max_elements: usize,
        max_layer: usize,
        ef_construction: usize,
        ef_search: usize,
    ) -> Self {
        Self::with_params_opt(
            dim,
            max_nb_connection,
            max_elements,
            max_layer,
            ef_construction,
            Some(ef_search),
        )
    }

    /// 从只读配置创建存储，保留调用方配置类型与 `&config` 签名。
    ///
    /// repo-wiki 的 `HnswConfig` 在自身边界实现 [`HnswConfigSource`]；
    /// 其他 L0-B 消费方可直接提供自己的只读参数来源。
    pub fn with_config<C: HnswConfigSource + ?Sized>(dim: usize, config: &C) -> Self {
        Self::with_params_opt(
            dim,
            config.max_nb_connection(),
            config.max_elements(),
            config.max_layer(),
            config.ef_construction(),
            config.ef_search(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn with_params_opt(
        dim: usize,
        max_nb_connection: usize,
        max_elements: usize,
        max_layer: usize,
        ef_construction: usize,
        ef_search: Option<usize>,
    ) -> Self {
        let hnsw = Hnsw::new(
            max_nb_connection,
            max_elements,
            max_layer,
            ef_construction,
            DistCosine,
        );
        Self {
            state: Arc::new(RwLock::new(HnswState {
                hnsw: Arc::new(hnsw),
                entries: Arc::new(HashMap::new()),
                id_to_dataid: Arc::new(HashMap::new()),
                tombstones: Arc::new(HashSet::new()),
                next_dataid: 0,
                generation: 0,
            })),
            dim,
            ef_search,
            build_params: HnswConfigSnapshot {
                max_nb_connection,
                max_elements,
                max_layer,
                ef_construction,
                ef_search,
            },
        }
    }

    /// 返回构造参数快照，供上层验证重建没有丢失自定义参数。
    pub fn config_snapshot(&self) -> HnswConfigSnapshot {
        self.build_params
    }

    /// 将 hnsw_rs 余弦距离转换为 `[0, 1]` 相似度分数。
    fn distance_to_score(distance: f32) -> f32 {
        (1.0 - distance).clamp(0.0, 1.0)
    }

    fn check_dim(&self, vector: &[f32]) -> Result<(), VectorError> {
        self.check_vector(vector, "query")
    }

    fn check_vector(&self, vector: &[f32], subject: &str) -> Result<(), VectorError> {
        if vector.len() != self.dim {
            return Err(VectorError::DimensionMismatch {
                expected: self.dim,
                actual: vector.len(),
            });
        }
        if vector.iter().any(|value| !value.is_finite()) {
            return Err(VectorError::NonFiniteVector {
                subject: subject.to_string(),
            });
        }
        Ok(())
    }

    /// 基于 Arc 快照在阻塞线程池执行 Top-K，不持有状态锁。
    pub async fn top_k_blocking(
        &self,
        query: Vec<f32>,
        k: usize,
    ) -> Result<Vec<VectorHit>, VectorError> {
        self.check_dim(&query)?;
        if k == 0 {
            return Ok(Vec::new());
        }
        let snapshot = self.search_snapshot()?;
        let ef_search = self.ef_search;
        tokio::task::spawn_blocking(move || {
            Self::search_snapshot_blocking(snapshot, query, k, ef_search)
        })
        .await?
    }

    fn search_snapshot(&self) -> Result<Arc<HnswSearchSnapshot>, VectorError> {
        let state = self
            .state
            .read()
            .map_err(|e| VectorError::RwLockPoisoned(e.to_string()))?;
        Ok(Arc::new(HnswSearchSnapshot {
            hnsw: Arc::clone(&state.hnsw),
            entries: Arc::clone(&state.entries),
            tombstones: Arc::clone(&state.tombstones),
        }))
    }

    fn search_snapshot_blocking(
        snapshot: Arc<HnswSearchSnapshot>,
        query: Vec<f32>,
        k: usize,
        ef_search: Option<usize>,
    ) -> Result<Vec<VectorHit>, VectorError> {
        if snapshot.entries.len() <= 64 {
            return Ok(Self::exact_search(&snapshot, &query, k));
        }
        let tombstone_count = snapshot.tombstones.len();
        let fetch_k = k
            .saturating_add(tombstone_count)
            .max(k.saturating_mul(TOMBSTONE_OVERFETCH_FACTOR));
        let ef = ef_search
            .unwrap_or_else(|| adaptive_ef_search(snapshot.entries.len()))
            .max(fetch_k.saturating_add(1));
        let neighbours = snapshot.hnsw.search(&query, fetch_k, ef);
        let mut hits: Vec<VectorHit> = neighbours
            .into_iter()
            .filter(|n| !snapshot.tombstones.contains(&n.d_id))
            .filter_map(|n| {
                snapshot
                    .entries
                    .get(&n.d_id)
                    .map(|(id, _)| VectorHit::new(id.clone(), Self::distance_to_score(n.distance)))
            })
            .collect();
        nexus_contracts::util::xts_top_k_by(&mut hits, k, |a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        hits.truncate(k);
        Ok(hits)
    }

    /// 小索引走精确扫描，避免 hnsw_rs 在极小图上随机层数导致不足 k 条。
    fn exact_search(snapshot: &HnswSearchSnapshot, query: &[f32], k: usize) -> Vec<VectorHit> {
        let mut hits: Vec<VectorHit> = snapshot
            .entries
            .iter()
            .filter(|(dataid, _)| !snapshot.tombstones.contains(dataid))
            .map(|(_, (id, vector))| {
                let distance = 1.0 - cosine_similarity_slices(query, vector);
                VectorHit::new(id.clone(), Self::distance_to_score(distance))
            })
            .collect();
        nexus_contracts::util::xts_top_k_by(&mut hits, k, |a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        hits.truncate(k);
        hits
    }
}

impl HnswStore {
    /// 在调用方已持有写锁时提交一条向量，供单条与批量路径共享。
    fn upsert_locked(state: &mut HnswState, id: &str, vector: &[f32]) {
        if let Some(&old_dataid) = Arc::make_mut(&mut state.id_to_dataid).get(id) {
            Arc::make_mut(&mut state.entries).remove(&old_dataid);
            Arc::make_mut(&mut state.tombstones).insert(old_dataid);
        }
        let dataid = state.next_dataid;
        state.next_dataid += 1;
        state.hnsw.insert((vector, dataid));
        Arc::make_mut(&mut state.entries).insert(dataid, (id.to_string(), vector.to_vec()));
        Arc::make_mut(&mut state.id_to_dataid).insert(id.to_string(), dataid);
        state.generation += 1;
    }
}

/// 按索引规模自适应调整搜索宽度。
fn adaptive_ef_search(len: usize) -> usize {
    if len < 10_000 {
        DEFAULT_EF_SEARCH
    } else if len < 100_000 {
        100
    } else {
        200
    }
}

impl VectorStore for HnswStore {
    type Meta = ();
    type Error = VectorError;

    /// 插入或更新向量；旧 DataId 墓碑化，新节点与映射在单个写锁内提交。
    fn upsert(&self, id: &str, vector: &[f32], _meta: Self::Meta) -> Result<(), Self::Error> {
        self.check_vector(vector, id)?;
        let mut state = self
            .state
            .write()
            .map_err(|e| VectorError::RwLockPoisoned(e.to_string()))?;
        Self::upsert_locked(&mut state, id, vector);
        Ok(())
    }

    /// KNN 检索；over-fetch 补偿墓碑，结果按 score 降序。
    fn top_k(&self, query: &[f32], k: usize, _ns: &str) -> Result<Vec<VectorHit>, Self::Error> {
        self.check_dim(query)?;
        if k == 0 {
            return Ok(Vec::new());
        }
        let snapshot = self.search_snapshot()?;
        if snapshot.entries.len() <= 64 {
            return Ok(Self::exact_search(&snapshot, query, k));
        }
        let tombstone_count = snapshot.tombstones.len();
        let fetch_k = k
            .saturating_add(tombstone_count)
            .max(k.saturating_mul(TOMBSTONE_OVERFETCH_FACTOR));
        let ef = self
            .ef_search
            .unwrap_or_else(|| adaptive_ef_search(snapshot.entries.len()))
            .max(fetch_k.saturating_add(1));
        let neighbours = snapshot.hnsw.search(query, fetch_k, ef);

        // HNSW 返回顺序不保证按距离升序，必须先完整排序再截断。
        let mut hits: Vec<VectorHit> = neighbours
            .into_iter()
            .filter(|n| !snapshot.tombstones.contains(&n.d_id))
            .filter_map(|n| {
                snapshot
                    .entries
                    .get(&n.d_id)
                    .map(|(id, _)| VectorHit::new(id.clone(), Self::distance_to_score(n.distance)))
            })
            .collect();
        nexus_contracts::util::xts_top_k_by(&mut hits, k, |a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        hits.truncate(k);
        Ok(hits)
    }

    /// 删除条目；ID 不存在时幂等返回，实际清除发生在 compact。
    fn remove(&self, id: &str) -> Result<(), Self::Error> {
        let mut state = self
            .state
            .write()
            .map_err(|e| VectorError::RwLockPoisoned(e.to_string()))?;
        let Some(dataid) = Arc::make_mut(&mut state.id_to_dataid).remove(id) else {
            return Ok(());
        };
        Arc::make_mut(&mut state.entries).remove(&dataid);
        Arc::make_mut(&mut state.tombstones).insert(dataid);
        state.generation += 1;
        Ok(())
    }

    /// 创建 512-dim、默认参数的存储。
    fn default() -> Self {
        Self::with_dim(DEFAULT_DIM)
    }
}

impl VectorStoreExt for HnswStore {
    /// 批量插入；先整体校验，再在单一写锁内原子提交。
    fn insert_batch(
        &self,
        entries: Vec<(String, Vec<f32>, Self::Meta)>,
    ) -> Result<(), Self::Error> {
        if entries.is_empty() {
            return Ok(());
        }
        for (id, vector, _) in &entries {
            if vector.len() != self.dim {
                return Err(VectorError::BatchDimensionMismatch {
                    entry_id: id.clone(),
                    expected: self.dim,
                    actual: vector.len(),
                });
            }
            self.check_vector(vector, id)?;
        }
        let mut state = self
            .state
            .write()
            .map_err(|e| VectorError::RwLockPoisoned(e.to_string()))?;
        for (id, vector, _) in entries {
            Self::upsert_locked(&mut state, &id, &vector);
        }
        Ok(())
    }

    /// 重建 HNSW 图清除墓碑；generation 冲突时丢弃旧快照并有限重试。
    fn compact(&self) -> Result<(), Self::Error> {
        const MAX_ATTEMPTS: usize = 4;

        for _ in 1..=MAX_ATTEMPTS {
            let (snapshot, generation) = {
                let state = self
                    .state
                    .read()
                    .map_err(|e| VectorError::RwLockPoisoned(e.to_string()))?;
                (Arc::clone(&state.entries), state.generation)
            };
            let new_hnsw = Hnsw::new(
                self.build_params.max_nb_connection,
                snapshot.len().max(self.build_params.max_elements),
                self.build_params.max_layer,
                self.build_params.ef_construction,
                DistCosine,
            );
            for (dataid, (_, vector)) in snapshot.iter() {
                new_hnsw.insert((vector.as_slice(), *dataid));
            }

            let mut state = self
                .state
                .write()
                .map_err(|e| VectorError::RwLockPoisoned(e.to_string()))?;
            if state.generation == generation {
                state.hnsw = Arc::new(new_hnsw);
                state.tombstones = Arc::new(HashSet::new());
                return Ok(());
            }
        }

        Err(VectorError::StaleSnapshot {
            attempts: MAX_ATTEMPTS,
        })
    }

    /// 返回条目数、维度、向量字节数与后端标识。
    fn stats(&self) -> Result<VectorStoreStats, Self::Error> {
        let state = self
            .state
            .read()
            .map_err(|e| VectorError::RwLockPoisoned(e.to_string()))?;
        let entry_count = state.entries.len();
        let memory_bytes = state
            .entries
            .values()
            .map(|(_, vec)| (vec.len() * std::mem::size_of::<f32>()) as u64)
            .sum();
        Ok(VectorStoreStats {
            entry_count,
            dimension: self.dim,
            memory_bytes,
            backend: VectorBackend::Hnsw,
        })
    }

    /// 返回 HNSW 后端标识。
    fn backend(&self) -> VectorBackend {
        VectorBackend::Hnsw
    }
}

#[cfg(test)]
mod tests;
