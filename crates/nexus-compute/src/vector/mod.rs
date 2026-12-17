//! 通用向量存储模块 — L0-B 计算基础面。
//!
//! A2 将 HNSW 生产实现自 repo-wiki 迁入，业务配置与错误由消费方边界适配。

pub mod hnsw_store;

pub use hnsw_store::{HnswConfigSnapshot, HnswConfigSource, HnswStore, VectorError};
