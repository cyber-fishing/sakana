//! 有界状态图跃迁轨迹环（`TransitionTrace`），用于确定性故障定位与猴子测试诊断。

use std::collections::VecDeque;
use std::fmt::Write as _;

use super::{StoreOp, SubgraphId};

/// 默认有界轨迹容量（常驻零无界增长）。
pub const DEFAULT_TRACE_CAPACITY: usize = 128;

/// 单次跃迁或访问门控裁决结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransitionOutcome {
    Allowed,
    Denied(String),
}

/// 轨迹环中保留的结构化跃迁记录。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransitionRecord {
    pub seq: u64,
    pub subgraph: SubgraphId,
    pub actor: String,
    pub from_node: String,
    pub action: String,
    pub to_node: String,
    pub outcome: TransitionOutcome,
    pub effects: Vec<StoreOp>,
}

/// 提交到 [`TransitionTrace::record`] 的未编号事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransitionEntry {
    pub subgraph: SubgraphId,
    pub actor: String,
    pub from_node: String,
    pub action: String,
    pub to_node: String,
    pub outcome: TransitionOutcome,
    pub effects: Vec<StoreOp>,
}

/// 有界环形状态图轨迹缓冲，内存上界恒定。
#[derive(Clone, Debug)]
pub struct TransitionTrace {
    cap: usize,
    next_seq: u64,
    records: VecDeque<TransitionRecord>,
}

impl Default for TransitionTrace {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_TRACE_CAPACITY)
    }
}

impl TransitionTrace {
    #[must_use]
    pub fn with_capacity(cap: usize) -> Self {
        let cap = cap.max(1);
        Self {
            cap,
            next_seq: 1,
            records: VecDeque::with_capacity(cap.min(256)),
        }
    }

    pub fn record(&mut self, entry: TransitionEntry) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        if self.records.len() >= self.cap {
            self.records.pop_front();
        }
        self.records.push_back(TransitionRecord {
            seq,
            subgraph: entry.subgraph,
            actor: entry.actor,
            from_node: entry.from_node,
            action: entry.action,
            to_node: entry.to_node,
            outcome: entry.outcome,
            effects: entry.effects,
        });
        seq
    }

    pub fn iter(&self) -> impl Iterator<Item = &TransitionRecord> {
        self.records.iter()
    }

    #[must_use]
    pub fn latest(&self) -> Option<&TransitionRecord> {
        self.records.back()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    #[must_use]
    pub fn denied_count(&self) -> usize {
        self.records
            .iter()
            .filter(|r| matches!(r.outcome, TransitionOutcome::Denied(_)))
            .count()
    }

    /// 输出最近 `limit` 条跃迁的紧凑诊断文本。
    #[must_use]
    pub fn format_diagnostics(&self, limit: usize) -> String {
        let skip = self.records.len().saturating_sub(limit);
        let mut out = String::new();
        for rec in self.records.iter().skip(skip) {
            let status = match &rec.outcome {
                TransitionOutcome::Allowed => "OK".to_owned(),
                TransitionOutcome::Denied(reason) => format!("DENIED({reason})"),
            };
            let eff = if rec.effects.is_empty() {
                "-".to_owned()
            } else {
                rec.effects
                    .iter()
                    .map(|op| op.token())
                    .collect::<Vec<_>>()
                    .join(",")
            };
            let _ = writeln!(
                out,
                "#{} [{}] {} | {} --({})--> {} | {} | stores: {}",
                rec.seq,
                rec.subgraph.code(),
                rec.actor,
                rec.from_node,
                rec.action,
                rec.to_node,
                status,
                eff
            );
        }
        out
    }
}
