//! 耦合积图 6 条跨图守恒定律（每一步后全量断言）。

use super::ProductState;
use crate::state_graph::{G1Node, G2Node, G3Node, G4Node, G5Node, StoreAccess, StoreId, StoreOp};

/// 断言 `G1 × G2 × G3 × G4 × G5` 全部 6 条跨图不变量。
pub fn assert_product_invariants(s: &ProductState, context: &str) {
    // 律 1：G1 与 G2 表面-焦点严格对齐（Hidden <=> Inactive；Settings <=> Settings*；Search* <=> SearchInput|ActionMenu）
    match s.g1 {
        G1Node::Hidden => {
            assert_eq!(
                s.g2,
                G2Node::Inactive,
                "{context}: Law1 violated: Hidden must pair with G2::Inactive, got {:?}",
                s.g2
            );
        }
        G1Node::Settings => {
            assert!(
                matches!(
                    s.g2,
                    G2Node::SettingsNav | G2Node::SettingsTextEdit | G2Node::HotkeyCapture
                ),
                "{context}: Law1 violated: Settings must pair with Settings* focus, got {:?}",
                s.g2
            );
        }
        G1Node::SearchApp
        | G1Node::SearchClipboard
        | G1Node::SearchFavorites
        | G1Node::SearchExt => {
            assert!(
                matches!(
                    s.g2,
                    G2Node::SearchInput | G2Node::ActionMenuOverlay | G2Node::InlinePromptOverlay
                ),
                "{context}: Law1 violated: Search modal {:?} paired with invalid G2 {:?}",
                s.g1,
                s.g2
            );
        }
    }

    // 律 2：G1::Hidden <=> G3::Restored 且隐藏态绝不残留 IME 句柄或 preedit（OnExit 清理不变量）
    if s.g1 == G1Node::Hidden {
        assert_eq!(
            s.g3,
            G3Node::Restored,
            "{context}: Law2 violated: Hidden must restore IME, got {:?}",
            s.g3
        );
        assert!(
            !s.saved_ime_held && !s.preedit_active,
            "{context}: Law2 violated: IME handle or preedit leaked in Hidden"
        );
    } else {
        assert_ne!(
            s.g3,
            G3Node::Restored,
            "{context}: Law2 violated: visible state {:?} cannot stay in G3::Restored",
            s.g1
        );
    }

    // 律 3：preedit_active 与 G3::ImeComposing 严格等价，且仅允许出现在 SearchInput 节点
    assert_eq!(
        s.preedit_active,
        s.g3 == G3Node::ImeComposing,
        "{context}: Law3 violated: preedit_active={} vs g3={:?}",
        s.preedit_active,
        s.g3
    );
    if s.g3 == G3Node::ImeComposing {
        assert!(
            s.g1.is_search() && s.g2 == G2Node::SearchInput,
            "{context}: Law3 violated: ImeComposing outside SearchInput ({:?}, {:?})",
            s.g1,
            s.g2
        );
    }

    // 律 4：模态存储隔离红线（SearchApp/SearchExt 禁写 S4/S5；Settings 禁写 S1/S4/S5；Hidden 全禁写）
    let write_s1 = StoreOp::new(StoreAccess::Write, StoreId::S1Session);
    let write_s2 = StoreOp::new(StoreAccess::Write, StoreId::S2Settings);
    let write_s4 = StoreOp::new(StoreAccess::Write, StoreId::S4Clipboard);
    let write_s5 = StoreOp::new(StoreAccess::Write, StoreId::S5Favorites);
    match s.g1 {
        G1Node::Hidden => {
            assert!(!s.g1.allows_store(write_s1));
            assert!(!s.g1.allows_store(write_s2));
            assert!(!s.g1.allows_store(write_s4));
            assert!(!s.g1.allows_store(write_s5));
        }
        G1Node::SearchApp | G1Node::SearchExt => {
            assert!(!s.g1.allows_store(write_s2));
            assert!(!s.g1.allows_store(write_s4));
            assert!(!s.g1.allows_store(write_s5));
        }
        G1Node::SearchClipboard => {
            assert!(!s.g1.allows_store(write_s2));
            assert!(s.g1.allows_store(write_s4));
            assert!(s.g1.allows_store(write_s5));
        }
        G1Node::SearchFavorites => {
            assert!(!s.g1.allows_store(write_s2));
            assert!(!s.g1.allows_store(write_s4));
            assert!(s.g1.allows_store(write_s5));
        }
        G1Node::Settings => {
            assert!(s.g1.allows_store(write_s2));
            assert!(!s.g1.allows_store(write_s1));
            assert!(!s.g1.allows_store(write_s4));
            assert!(!s.g1.allows_store(write_s5));
        }
    }

    // 律 5：内存上界守恒（Trimmed 态剪贴板缓存必须为 0，且任何状态 <= 32；Trace 有界 <= 128）
    if s.g4 == G4Node::Trimmed {
        assert_eq!(
            s.clip_cache_entries, 0,
            "{context}: Law5 violated: Trimmed state kept {} cache entries",
            s.clip_cache_entries
        );
    }
    assert!(
        s.clip_cache_entries <= 32,
        "{context}: Law5 violated: clip cache exceeded 32 ({})",
        s.clip_cache_entries
    );
    assert!(
        s.trace.len() <= crate::state_graph::DEFAULT_TRACE_CAPACITY,
        "{context}: Law5 violated: trace exceeded ring capacity"
    );

    // 律 6：G5 票据与在途激活一致（Hidden / Settings 下绝不可残留 activation_in_flight 或 pending_ticket）
    if !s.g1.is_search() {
        assert!(
            !s.activation_in_flight && s.pending_ticket_gen.is_none() && s.g5 == G5Node::Dormant,
            "{context}: Law6 violated: stale async state leaked into {:?}: g5={:?}",
            s.g1,
            s.g5
        );
    }
}
