//! L2 纯 Sans-IO 耦合积图模型检验（4 种子 × 5,000 步 = 20,000 步覆盖率引导漫步 + ddmin 收缩）。

use super::harness::{
    CoverageGuidedScheduler, DeterministicRng, ProductEvent, ProductState,
    assert_product_invariants, recover_product_to_safe_base, shrink_minimal, step_product,
};
use super::{G1Node, G2Node, G3Node, G4Node, G5Node};
use std::collections::BTreeSet;

fn run_product_walk(seed: u64, steps: usize) -> (usize, usize, u8) {
    let mut rng = DeterministicRng::new(seed);
    let mut scheduler = CoverageGuidedScheduler::default();
    let mut state = ProductState::default();
    let base_weights = vec![1u64; ProductEvent::ALL.len()];

    let mut seen_g1 = BTreeSet::new();
    let mut seen_g2 = BTreeSet::new();
    let mut seen_g3 = BTreeSet::new();
    let mut seen_g4 = BTreeSet::new();
    let mut seen_g5 = BTreeSet::new();

    for step in 0..steps {
        let fp = state.fingerprint();
        scheduler.observe_state(&fp, state.compound_depth());
        let idx = scheduler.pick_op(&fp, &base_weights, &mut rng);
        let ev = ProductEvent::ALL[idx];
        let _ = step_product(&mut state, ev);
        assert_product_invariants(&state, &format!("seed={seed} step={step} ev={ev:?}"));

        seen_g1.insert(state.g1);
        seen_g2.insert(state.g2);
        seen_g3.insert(state.g3);
        seen_g4.insert(state.g4);
        seen_g5.insert(state.g5);

        // 每 250 步校验一次全局有界回源
        if step > 0 && step % 250 == 0 {
            let mut clone = state.clone();
            let recovery_steps = recover_product_to_safe_base(&mut clone);
            assert!(
                recovery_steps <= 6,
                "seed={seed} step={step}: recovery took {recovery_steps} steps"
            );
            assert_eq!(clone.g1, G1Node::Hidden);
            assert_eq!(clone.g2, G2Node::Inactive);
            assert_eq!(clone.g3, G3Node::Restored);
            assert_eq!(clone.g4, G4Node::Trimmed);
            assert_eq!(clone.g5, G5Node::Dormant);
            assert_product_invariants(&clone, &format!("seed={seed} step={step} after_recover"));
        }
    }

    // 覆盖率引导必须触达 G1/G2/G3/G4 全部节点以及 G5 核心活跃节点
    assert_eq!(
        seen_g1.len(),
        G1Node::ALL.len(),
        "seed={seed}: G1 missed nodes"
    );
    assert_eq!(
        seen_g2.len(),
        G2Node::ALL.len(),
        "seed={seed}: G2 missed nodes"
    );
    assert_eq!(
        seen_g3.len(),
        G3Node::ALL.len(),
        "seed={seed}: G3 missed nodes"
    );
    assert_eq!(
        seen_g4.len(),
        G4Node::ALL.len(),
        "seed={seed}: G4 missed nodes"
    );
    assert!(seen_g5.contains(&G5Node::Dormant));
    assert!(seen_g5.contains(&G5Node::QueryPending));
    assert!(seen_g5.contains(&G5Node::Activating));
    assert!(
        state.denied_attempts > 0,
        "seed={seed}: must exercise access denials"
    );

    let report = scheduler.report();
    (
        report.unique_states,
        report.unique_edges,
        report.max_compound_depth,
    )
}

#[test]
fn l2_product_graph_20000_step_coverage_guided_model_check() {
    let seeds = [0x5A4A_0001u64, 0x5A4A_0002, 0x5A4A_0003, 0x5A4A_0004];
    for seed in seeds {
        let (states, edges, depth) = run_product_walk(seed, 5_000);
        assert!(
            states >= 120,
            "seed={seed}: too few unique compound states ({states})"
        );
        assert!(
            edges >= 1_500,
            "seed={seed}: too few unique edges ({edges})"
        );
        assert!(
            depth >= 4,
            "seed={seed}: failed to reach 4D+ compound depth ({depth})"
        );
    }
}

#[test]
fn l2_ddmin_shrinker_reduces_failing_trace_to_minimal_sequence() {
    // 构造一条 60 步噪声序列，仅需 OpenSettings -> BeginHotkeyCapture -> ProbeWriteClipboard 即可触发人工故障
    let mut ops = vec![ProductEvent::OpenApp; 20];
    ops.push(ProductEvent::OpenSettings);
    ops.extend(vec![ProductEvent::EditQuery; 15]);
    ops.push(ProductEvent::BeginHotkeyCapture);
    ops.extend(vec![ProductEvent::MemoryTrim; 20]);
    ops.push(ProductEvent::ProbeWriteClipboardFromCurrent);

    let minimal = shrink_minimal(&ops, 200, |seq| {
        let mut s = ProductState::default();
        let mut saw_hotkey_denial = false;
        for &ev in seq {
            let out = step_product(&mut s, ev);
            if s.g2 == G2Node::HotkeyCapture
                && ev == ProductEvent::ProbeWriteClipboardFromCurrent
                && out == super::harness::ProductStepOutcome::Denied
            {
                saw_hotkey_denial = true;
            }
        }
        saw_hotkey_denial
    });

    assert_eq!(
        minimal,
        vec![
            ProductEvent::OpenSettings,
            ProductEvent::BeginHotkeyCapture,
            ProductEvent::ProbeWriteClipboardFromCurrent,
        ]
    );
}
