//! Repo Wiki HNSW 兼容边界。
//!
//! 对应架构层:L5 Knowledge
//! 对应任务:A2 — 通用实现迁至 L0-B `nexus-compute`，本模块只保留路径兼容
//! 与 Wiki 配置适配，不再承载第二份 HNSW 实现。

use nexus_compute::HnswConfigSource;

pub use nexus_compute::HnswStore;

impl HnswConfigSource for crate::types::HnswConfig {
    fn max_nb_connection(&self) -> usize {
        self.max_nb_connection
    }

    fn max_elements(&self) -> usize {
        self.max_elements
    }

    fn max_layer(&self) -> usize {
        self.max_layer
    }

    fn ef_construction(&self) -> usize {
        self.ef_construction
    }

    fn ef_search(&self) -> Option<usize> {
        self.ef_search
    }
}
