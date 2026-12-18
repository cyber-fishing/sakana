//! 纯 Sans-IO 跨图模型检验与覆盖率引导有状态猴子测试基础设施（L2 / L3 / L4 共用）。
//!
//! 四大复用组件：
//! 1. [`DeterministicRng`]：零依赖可重现 XorShift64 伪随机数生成器；
//! 2. [`shrink_minimal`]：前缀二分 + Delta-Debugging（`ddmin`）+ 1-minimal 最小复现收缩器；
//! 3. [`CoverageGuidedScheduler`]：按 `(state_fingerprint, op_idx)` 逆频次新颖度加权调度器，
//!    让猴子主动钻入深层复合状态，而不是在 `Hidden/Idle` 原地打转；
//! 4. [`ProductState`] / [`step_product`] / [`recover_product_to_safe_base`]：
//!    `G1 × G2 × G3 × G4 × G5` 耦合积图无 IO 预言机。

pub mod product;
pub mod product_laws;

pub use product::{
    ProductEvent, ProductState, ProductStepOutcome, recover_product_to_safe_base, step_product,
};
pub use product_laws::assert_product_invariants;

use std::collections::BTreeMap;

/// 零依赖可重现 XorShift64 伪随机数生成器。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    pub const fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    pub const fn next_usize(&mut self, bound: usize) -> usize {
        if bound == 0 {
            return 0;
        }
        (self.next_u64() as usize) % bound
    }

    pub const fn next_bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }

    pub fn choose_weighted(&mut self, weights: &[u64]) -> usize {
        let total: u64 = weights.iter().copied().fold(0u64, u64::saturating_add);
        if total == 0 {
            return 0;
        }
        let mut pick = self.next_u64() % total;
        for (idx, &w) in weights.iter().enumerate() {
            if pick < w {
                return idx;
            }
            pick -= w;
        }
        weights.len().saturating_sub(1)
    }
}

/// 将失败操作序列收缩为最小可复现序列（前缀二分 + `ddmin` 分块缩减 + 1-minimal 单删扫尾）。
pub fn shrink_minimal<Op, F>(ops: &[Op], max_probes: usize, mut fails: F) -> Vec<Op>
where
    Op: Clone,
    F: FnMut(&[Op]) -> bool,
{
    let mut current = ops.to_vec();
    if current.len() <= 1 || max_probes == 0 {
        return current;
    }

    let mut probes = 0usize;
    let mut try_candidate = |cand: &[Op], probes: &mut usize| -> bool {
        if *probes >= max_probes {
            return false;
        }
        *probes += 1;
        fails(cand)
    };

    // 1. 快速前缀二分：多数状态机故障远早于序列末尾触发。
    let mut lo = 1usize;
    let mut hi = current.len();
    while lo < hi && probes < max_probes {
        let mid = lo + (hi - lo) / 2;
        if try_candidate(&current[..mid], &mut probes) {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    current.truncate(hi);

    // 2. 经典 Delta-Debugging（ddmin）。
    let mut n = 2usize;
    while current.len() >= 2 && probes < max_probes {
        let len = current.len();
        let chunk = len.div_ceil(n);
        let mut reduced = false;

        let chunks = n;
        for i in 0..chunks {
            if probes >= max_probes {
                break;
            }
            let start = (i * chunk).min(len);
            let end = ((i + 1) * chunk).min(len);
            if start >= end || (start == 0 && end == len) {
                continue;
            }
            if try_candidate(&current[start..end], &mut probes) {
                current = current[start..end].to_vec();
                n = 2;
                reduced = true;
                break;
            }
        }
        if reduced {
            continue;
        }

        for i in 0..chunks {
            if probes >= max_probes {
                break;
            }
            let start = (i * chunk).min(len);
            let end = ((i + 1) * chunk).min(len);
            if start >= end {
                continue;
            }
            let mut complement = Vec::with_capacity(len - (end - start));
            complement.extend_from_slice(&current[..start]);
            complement.extend_from_slice(&current[end..]);
            if !complement.is_empty() && try_candidate(&complement, &mut probes) {
                current = complement;
                n = n.saturating_sub(1).max(2);
                reduced = true;
                break;
            }
        }
        if !reduced {
            if n >= current.len() {
                break;
            }
            n = (n * 2).min(current.len());
        }
    }

    // 3. 1-minimal 尾部到头部单元素移除。
    let mut changed = true;
    while changed && current.len() > 1 && probes < max_probes {
        changed = false;
        let mut idx = current.len();
        while idx > 0 && probes < max_probes {
            idx -= 1;
            let mut cand = Vec::with_capacity(current.len() - 1);
            cand.extend_from_slice(&current[..idx]);
            cand.extend_from_slice(&current[idx + 1..]);
            if try_candidate(&cand, &mut probes) {
                current = cand;
                changed = true;
                break;
            }
        }
    }

    current
}

/// 覆盖率引导调度统计。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CoverageReport {
    pub total_steps: usize,
    pub unique_states: usize,
    pub unique_edges: usize,
    pub max_compound_depth: u8,
}

/// 聪明的猴子调度器：对未探索/低频 `(state_fp, op_idx)` 边赋予高达 `64x` 新颖度权重。
#[derive(Clone, Debug, Default)]
pub struct CoverageGuidedScheduler {
    state_visits: BTreeMap<String, u32>,
    edge_visits: BTreeMap<(String, usize), u32>,
    total_steps: usize,
    max_compound_depth: u8,
}

impl CoverageGuidedScheduler {
    pub fn observe_state(&mut self, state_fp: &str, compound_depth: u8) {
        *self.state_visits.entry(state_fp.to_owned()).or_insert(0) += 1;
        if compound_depth > self.max_compound_depth {
            self.max_compound_depth = compound_depth;
        }
    }

    pub fn pick_op(
        &mut self,
        state_fp: &str,
        base_weights: &[u64],
        rng: &mut DeterministicRng,
    ) -> usize {
        let mut weights = Vec::with_capacity(base_weights.len());
        for (op_idx, &base) in base_weights.iter().enumerate() {
            if base == 0 {
                weights.push(0);
                continue;
            }
            let visits = self
                .edge_visits
                .get(&(state_fp.to_owned(), op_idx))
                .copied()
                .unwrap_or(0);
            let novelty = match visits {
                0 => 64u64,
                1 => 24,
                2 => 10,
                3..=5 => 4,
                _ => 1,
            };
            weights.push(base.saturating_mul(novelty));
        }
        let chosen = rng.choose_weighted(&weights);
        *self
            .edge_visits
            .entry((state_fp.to_owned(), chosen))
            .or_insert(0) += 1;
        self.total_steps += 1;
        chosen
    }

    #[must_use]
    pub fn report(&self) -> CoverageReport {
        CoverageReport {
            total_steps: self.total_steps,
            unique_states: self.state_visits.len(),
            unique_edges: self.edge_visits.len(),
            max_compound_depth: self.max_compound_depth,
        }
    }
}
