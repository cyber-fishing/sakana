//! L1 静态图代数、Tarjan SCC == 1、BFS 有界回源、存储访问范围门控与文档零漂移校验。

use super::catalog::{
    all_specs, g1_surface_modal_spec, g2_focus_overlay_spec, g3_ime_lifecycle_spec,
    g4_clipboard_memory_spec, g5_ext_async_tickets_spec,
};
use super::{
    AccessScopeContext, EdgeSpec, G1Node, G2Node, G3Node, GraphViolation, NodeSpec, StoreAccess,
    StoreId, StoreOp, TransitionTrace, bfs_return_distances, check_search_mutation,
    check_settings_write, check_store_access, render_mermaid, verify_graph,
};
use std::collections::BTreeSet;
use std::path::PathBuf;

#[test]
fn l1_all_five_subgraphs_are_strongly_connected_and_valid() {
    for spec in all_specs() {
        let summary = verify_graph(&spec).unwrap_or_else(|errs| {
            panic!("subgraph {} failed verification: {errs:#?}", spec.title);
        });
        assert_eq!(summary.scc_count, 1, "{} must have SCC == 1", spec.title);
        assert!(summary.node_count >= 5);
        assert!(summary.edge_count >= summary.node_count);

        // BFS 证明每个节点都有有限步路径回到静止初始态（无死锁陷阱）
        let dists = bfs_return_distances(&spec, &spec.initial_node);
        assert_eq!(
            dists.len(),
            spec.nodes.len(),
            "{}: not every node can return to {}",
            spec.title,
            spec.initial_node
        );
        for (node, d) in &dists {
            assert!(
                *d <= 4,
                "{}: node {node} return distance {d} too deep",
                spec.title
            );
        }
    }
}

#[test]
fn l1_runtime_enums_match_catalog_node_sets_exactly() {
    let ids = |spec: super::GraphSpec| -> BTreeSet<String> {
        spec.nodes.into_iter().map(|n| n.id).collect()
    };
    let g1_enum: BTreeSet<String> = G1Node::ALL.iter().map(|n| n.node_id().to_owned()).collect();
    assert_eq!(g1_enum, ids(g1_surface_modal_spec()));

    let g2_enum: BTreeSet<String> = G2Node::ALL.iter().map(|n| n.node_id().to_owned()).collect();
    assert_eq!(g2_enum, ids(g2_focus_overlay_spec()));

    let g3_enum: BTreeSet<String> = G3Node::ALL.iter().map(|n| n.node_id().to_owned()).collect();
    assert_eq!(g3_enum, ids(g3_ime_lifecycle_spec()));

    let g4_enum: BTreeSet<String> = super::G4Node::ALL
        .iter()
        .map(|n| n.node_id().to_owned())
        .collect();
    assert_eq!(g4_enum, ids(g4_clipboard_memory_spec()));

    let g5_enum: BTreeSet<String> = super::G5Node::ALL
        .iter()
        .map(|n| n.node_id().to_owned())
        .collect();
    assert_eq!(g5_enum, ids(g5_ext_async_tickets_spec()));
}

#[test]
fn l1_verifier_rejects_dead_end_unlisted_action_and_forbidden_store() {
    let mut broken = g1_surface_modal_spec();
    // 1. 添加无出边死锁节点
    broken.nodes.push(NodeSpec {
        id: "DeadEnd".into(),
        label: "死锁态".into(),
        user_visible_state: "无出边".into(),
        allowed_actions: vec!["noop".into()],
        allowed_stores: vec![StoreOp::new(StoreAccess::Write, StoreId::S1Session)],
        forbidden_stores: vec![StoreOp::new(StoreAccess::Write, StoreId::S2Settings)],
        on_exit: "none".into(),
        blocks_search_input: true, // 故意违反：blocking 节点却允许 write:S1
        blocks_settings_write: true,
    });
    // 2. 添加未列入白名单动作 + 触碰禁止存储的非法边
    broken.edges.push(EdgeSpec {
        from: "SearchApp".into(),
        action: "illegal_bypass".into(),
        guard: String::new(),
        to: "DeadEnd".into(),
        store_effects: vec![StoreOp::new(StoreAccess::Write, StoreId::S4Clipboard)],
    });

    let errs = verify_graph(&broken).expect_err("broken graph must fail verification");
    assert!(
        errs.iter()
            .any(|e| matches!(e, GraphViolation::NotStronglyConnected { scc_count: 2, .. }))
    );
    assert!(errs.iter().any(
        |e| matches!(e, GraphViolation::UnlistedAction { action, .. } if action == "illegal_bypass")
    ));
    assert!(errs.iter().any(|e| matches!(
        e,
        GraphViolation::ForbiddenStoreEffect {
            op: StoreOp {
                access: StoreAccess::Write,
                store: StoreId::S4Clipboard
            },
            ..
        }
    )));
    assert!(
        errs.iter().any(
            |e| matches!(e, GraphViolation::BlockingNodeAllowsSearchWrite(n) if n == "DeadEnd")
        )
    );
}

#[test]
fn l1_access_scope_gate_enforces_modal_and_overlay_isolation() {
    let mut trace = TransitionTrace::default();

    // ActionMenuOverlay 必须阻断搜索变更
    let overlay_ctx = AccessScopeContext {
        g1: G1Node::SearchClipboard,
        g2: G2Node::ActionMenuOverlay,
        g3: G3Node::ForcedEnglish,
    };
    assert!(check_search_mutation(overlay_ctx, "user", "select_next", Some(&mut trace)).is_err());

    // SearchApp 不得写 S4Clipboard 或 S5Favorites 或 S2Settings
    for forbidden in [
        StoreOp::new(StoreAccess::Write, StoreId::S2Settings),
        StoreOp::new(StoreAccess::Write, StoreId::S4Clipboard),
        StoreOp::new(StoreAccess::Write, StoreId::S5Favorites),
    ] {
        assert!(
            check_store_access(
                G1Node::SearchApp,
                forbidden,
                "app",
                "mutate",
                Some(&mut trace)
            )
            .is_err()
        );
    }

    // Settings 独占 UI 侧 Write(S2Settings)
    let settings_ctx = AccessScopeContext {
        g1: G1Node::Settings,
        g2: G2Node::SettingsNav,
        g3: G3Node::ForcedEnglish,
    };
    assert!(check_settings_write(settings_ctx, "user", "apply", Some(&mut trace)).is_ok());
    assert!(check_search_mutation(settings_ctx, "user", "type", Some(&mut trace)).is_err());

    let search_ctx = AccessScopeContext {
        g1: G1Node::SearchApp,
        g2: G2Node::SearchInput,
        g3: G3Node::ForcedEnglish,
    };
    assert!(check_settings_write(search_ctx, "user", "apply", Some(&mut trace)).is_err());
    assert!(check_search_mutation(search_ctx, "user", "type", Some(&mut trace)).is_ok());
    assert!(trace.denied_count() >= 6);
}

#[test]
fn l1_design_doc_mermaid_diagrams_have_zero_drift() {
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf();
    let doc_path = workspace_root.join("docs/state-graph-design.md");
    let content = std::fs::read_to_string(&doc_path)
        .unwrap_or_else(|e| panic!("missing {}: {e}", doc_path.display()));

    for spec in all_specs() {
        let code = spec.subgraph.code();
        let start_marker = format!("<!-- BEGIN GENERATED: {code} -->");
        let end_marker = format!("<!-- END GENERATED: {code} -->");
        let start = content.find(&start_marker).unwrap_or_else(|| {
            panic!("missing marker `{start_marker}` in docs/state-graph-design.md")
        });
        let end = content.find(&end_marker).unwrap_or_else(|| {
            panic!("missing marker `{end_marker}` in docs/state-graph-design.md")
        });
        let actual_block = &content[start + start_marker.len()..end];
        let expected_block = format!("\n```mermaid\n{}```\n", render_mermaid(&spec));
        assert_eq!(
            actual_block, expected_block,
            "Mermaid drift detected for {code} in docs/state-graph-design.md"
        );
    }
}
