//! 常驻服务（D1）启动时自算的内存预算，见设计文档 `docs/agent/plans/d1-resident-service.md`「内存预算」。
//!
//! 预算 = `probed_gpu_available_bytes(current_ram_bytes())`：与 `/capabilities` 同一公式（保守档），
//! 作为 `allocated_budget_bytes: Some(bytes)` 传给加载账本与 oMLX 的 `--memory-guard-gb`。
//! 推荐接口继续传 `None`，保持今天不扣 1 GB 余量的推荐行为。

use idoris_recommender::chat_recommendation::probed_gpu_available_bytes;

use crate::host_facts::current_ram_bytes;

/// 启动时自算的内存预算字节数；探测物理内存失败时返回 `None`（调用方按「没有额度」处理）。
pub fn self_computed_budget_bytes() -> Option<u64> {
    let ram_bytes = current_ram_bytes().ok()?;
    Some(budget_from_ram(ram_bytes))
}

/// 纯函数：给定物理内存字节数算预算，便于测试。
pub fn budget_from_ram(ram_bytes: u64) -> u64 {
    probed_gpu_available_bytes(ram_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn budget_matches_probed_gpu_available_bytes() {
        for gib in [16u64, 32, 48, 64] {
            let ram_bytes = gib * GIB;
            let budget = budget_from_ram(ram_bytes);
            assert_eq!(budget, probed_gpu_available_bytes(ram_bytes));
            assert!(
                budget > GIB,
                "{gib} GiB 的预算应大于 1 GiB，实际 {budget} 字节"
            );
        }
    }
}
