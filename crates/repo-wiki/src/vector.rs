//! 向量索引模块 — HNSW 生产路径(W1-R1 后唯一存活实现)
//!
//! 历史形态:本模块曾同时承载 `VectorIndex`(内存 KNN,≤1000 entry fallback)、
//! `MemoryKnnStore`(`VectorStore` trait 适配器)与 `parallel.rs`(KNN 批量
//! ComputeBridge 并行注入)。W1-R1 减法裁决(ADR-L5-3):三者生产零流量
//! (store.rs 已切换 HnswStore,唯一外部引用是测试/bench),物理删除;
//! `WikiStore` 的 dense 通道与 `chimera-mas` 上下文索引均以 `HnswStore`
//! 为唯一生产实现。
pub mod hnsw_store;
