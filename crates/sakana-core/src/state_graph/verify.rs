//! Tarjan 强连通分量校验器、存储权限范围检查器、BFS 有界回源检验与确定性 Mermaid 导出器。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::{self, Write as _};

use super::{GraphSpec, NodeSpec, StoreAccess, StoreId, StoreOp};

/// [`verify_graph`] 检出的单条结构、强连通或访问范围违例。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GraphViolation {
    EmptyGraph,
    DuplicateNode(String),
    MissingInitialNode(String),
    DanglingEdge {
        from: String,
        action: String,
        to: String,
        missing: String,
    },
    UnlistedAction {
        node: String,
        action: String,
    },
    ForbiddenStoreEffect {
        node: String,
        action: String,
        op: StoreOp,
        reason: String,
    },
    BlockingNodeAllowsSearchWrite(String),
    BlockingNodeAllowsSettingsWrite(String),
    NotStronglyConnected {
        scc_count: usize,
        components: Vec<Vec<String>>,
    },
}

impl fmt::Display for GraphViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyGraph => write!(f, "state graph must contain at least one node"),
            Self::DuplicateNode(id) => write!(f, "duplicate node id '{id}'"),
            Self::MissingInitialNode(id) => {
                write!(f, "initial node '{id}' is not declared in nodes")
            }
            Self::DanglingEdge {
                from,
                action,
                to,
                missing,
            } => write!(
                f,
                "edge {from} --({action})--> {to} references unknown node '{missing}'"
            ),
            Self::UnlistedAction { node, action } => {
                write!(
                    f,
                    "edge action '{action}' is not whitelisted on node '{node}'"
                )
            }
            Self::ForbiddenStoreEffect {
                node,
                action,
                op,
                reason,
            } => write!(
                f,
                "node '{node}' action '{action}' emitted forbidden store op '{op}': {reason}"
            ),
            Self::BlockingNodeAllowsSearchWrite(node) => write!(
                f,
                "node '{node}' sets blocks_search_input=true but allows write:S1"
            ),
            Self::BlockingNodeAllowsSettingsWrite(node) => write!(
                f,
                "node '{node}' sets blocks_settings_write=true but allows write:S2"
            ),
            Self::NotStronglyConnected {
                scc_count,
                components,
            } => write!(
                f,
                "graph is not strongly connected: found {scc_count} SCCs ({components:?})"
            ),
        }
    }
}

/// [`verify_graph`] 校验通过后的摘要。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphVerificationSummary {
    pub node_count: usize,
    pub edge_count: usize,
    pub scc_count: usize,
}

/// 通过 Tarjan 算法计算有向图的全部强连通分量（输出按字典序确定性排序）。
#[must_use]
pub fn compute_sccs(spec: &GraphSpec) -> Vec<Vec<String>> {
    let n = spec.nodes.len();
    if n == 0 {
        return Vec::new();
    }
    let mut id_to_idx: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, node) in spec.nodes.iter().enumerate() {
        id_to_idx.entry(node.id.as_str()).or_insert(idx);
    }
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for edge in &spec.edges {
        if let (Some(&u), Some(&v)) = (
            id_to_idx.get(edge.from.as_str()),
            id_to_idx.get(edge.to.as_str()),
        ) {
            adj[u].push(v);
        }
    }
    for neighbors in &mut adj {
        neighbors.sort_unstable();
        neighbors.dedup();
    }

    struct Tarjan<'a> {
        adj: &'a [Vec<usize>],
        index: usize,
        indices: Vec<Option<usize>>,
        lowlink: Vec<usize>,
        on_stack: Vec<bool>,
        stack: Vec<usize>,
        sccs: Vec<Vec<usize>>,
    }

    impl Tarjan<'_> {
        fn strongconnect(&mut self, v: usize) {
            self.indices[v] = Some(self.index);
            self.lowlink[v] = self.index;
            self.index += 1;
            self.stack.push(v);
            self.on_stack[v] = true;

            for &w in &self.adj[v] {
                if self.indices[w].is_none() {
                    self.strongconnect(w);
                    self.lowlink[v] = self.lowlink[v].min(self.lowlink[w]);
                } else if self.on_stack[w]
                    && let Some(w_idx) = self.indices[w]
                {
                    self.lowlink[v] = self.lowlink[v].min(w_idx);
                }
            }

            if Some(self.lowlink[v]) == self.indices[v] {
                let mut component = Vec::new();
                while let Some(w) = self.stack.pop() {
                    self.on_stack[w] = false;
                    component.push(w);
                    if w == v {
                        break;
                    }
                }
                self.sccs.push(component);
            }
        }
    }

    let mut state = Tarjan {
        adj: &adj,
        index: 0,
        indices: vec![None; n],
        lowlink: vec![0; n],
        on_stack: vec![false; n],
        stack: Vec::new(),
        sccs: Vec::new(),
    };
    for v in 0..n {
        if state.indices[v].is_none() {
            state.strongconnect(v);
        }
    }

    let mut named: Vec<Vec<String>> = state
        .sccs
        .into_iter()
        .map(|comp| {
            let mut ids: Vec<String> = comp
                .into_iter()
                .filter_map(|i| spec.nodes.get(i).map(|node| node.id.clone()))
                .collect();
            ids.sort();
            ids
        })
        .collect();
    named.sort();
    named
}

/// 静态校验：引用完整性 + 白名单操作 + 存储访问范围 + 写门控对齐 + Tarjan `SCC == 1`。
pub fn verify_graph(spec: &GraphSpec) -> Result<GraphVerificationSummary, Vec<GraphViolation>> {
    let mut violations = Vec::new();
    if spec.nodes.is_empty() {
        violations.push(GraphViolation::EmptyGraph);
        return Err(violations);
    }

    let mut nodes_by_id: BTreeMap<&str, &NodeSpec> = BTreeMap::new();
    let search_write = StoreOp::new(StoreAccess::Write, StoreId::S1Session);
    let settings_write = StoreOp::new(StoreAccess::Write, StoreId::S2Settings);
    for node in &spec.nodes {
        if nodes_by_id.insert(node.id.as_str(), node).is_some() {
            violations.push(GraphViolation::DuplicateNode(node.id.clone()));
        }
        if node.blocks_search_input && node.allowed_stores.contains(&search_write) {
            violations.push(GraphViolation::BlockingNodeAllowsSearchWrite(
                node.id.clone(),
            ));
        }
        if node.blocks_settings_write && node.allowed_stores.contains(&settings_write) {
            violations.push(GraphViolation::BlockingNodeAllowsSettingsWrite(
                node.id.clone(),
            ));
        }
    }

    if !nodes_by_id.contains_key(spec.initial_node.as_str()) {
        violations.push(GraphViolation::MissingInitialNode(
            spec.initial_node.clone(),
        ));
    }

    for edge in &spec.edges {
        let Some(src) = nodes_by_id.get(edge.from.as_str()).copied() else {
            violations.push(GraphViolation::DanglingEdge {
                from: edge.from.clone(),
                action: edge.action.clone(),
                to: edge.to.clone(),
                missing: edge.from.clone(),
            });
            continue;
        };
        if !nodes_by_id.contains_key(edge.to.as_str()) {
            violations.push(GraphViolation::DanglingEdge {
                from: edge.from.clone(),
                action: edge.action.clone(),
                to: edge.to.clone(),
                missing: edge.to.clone(),
            });
        }
        if !src.allowed_actions.iter().any(|a| a == &edge.action) {
            violations.push(GraphViolation::UnlistedAction {
                node: src.id.clone(),
                action: edge.action.clone(),
            });
        }
        let allowed_set: BTreeSet<StoreOp> = src.allowed_stores.iter().copied().collect();
        let forbidden_set: BTreeSet<StoreOp> = src.forbidden_stores.iter().copied().collect();
        for &op in &edge.store_effects {
            if forbidden_set.contains(&op) {
                violations.push(GraphViolation::ForbiddenStoreEffect {
                    node: src.id.clone(),
                    action: edge.action.clone(),
                    op,
                    reason: "explicitly listed in node.forbidden_stores".to_owned(),
                });
            } else if !allowed_set.contains(&op) {
                violations.push(GraphViolation::ForbiddenStoreEffect {
                    node: src.id.clone(),
                    action: edge.action.clone(),
                    op,
                    reason: "not declared in node.allowed_stores".to_owned(),
                });
            }
            if src.blocks_search_input && op == search_write {
                violations.push(GraphViolation::ForbiddenStoreEffect {
                    node: src.id.clone(),
                    action: edge.action.clone(),
                    op,
                    reason: "source node blocks search session writes".to_owned(),
                });
            }
            if src.blocks_settings_write && op == settings_write {
                violations.push(GraphViolation::ForbiddenStoreEffect {
                    node: src.id.clone(),
                    action: edge.action.clone(),
                    op,
                    reason: "source node blocks settings writes".to_owned(),
                });
            }
        }
    }

    let sccs = compute_sccs(spec);
    if sccs.len() != 1 {
        violations.push(GraphViolation::NotStronglyConnected {
            scc_count: sccs.len(),
            components: sccs,
        });
    }

    if violations.is_empty() {
        Ok(GraphVerificationSummary {
            node_count: spec.nodes.len(),
            edge_count: spec.edges.len(),
            scc_count: 1,
        })
    } else {
        Err(violations)
    }
}

/// 在反向图上做 BFS，返回每个节点回到 `target`（静止态）的最短步数。
/// 若有节点无法回到 `target`，其距离不在结果 Map 中。
#[must_use]
pub fn bfs_return_distances(spec: &GraphSpec, target: &str) -> BTreeMap<String, usize> {
    let mut rev_adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for edge in &spec.edges {
        rev_adj
            .entry(edge.to.as_str())
            .or_default()
            .push(edge.from.as_str());
    }
    let mut dist = BTreeMap::new();
    if !spec.nodes.iter().any(|n| n.id == target) {
        return dist;
    }
    let mut queue = VecDeque::new();
    dist.insert(target.to_owned(), 0usize);
    queue.push_back(target);
    while let Some(cur) = queue.pop_front() {
        let d = dist[cur];
        if let Some(preds) = rev_adj.get(cur) {
            for &pred in preds {
                if !dist.contains_key(pred) {
                    dist.insert(pred.to_owned(), d + 1);
                    queue.push_back(pred);
                }
            }
        }
    }
    dist
}

/// 直接由 [`GraphSpec`] 渲染确定性 Mermaid `flowchart TD`（零 HTML 标签，零漂移校验）。
#[must_use]
pub fn render_mermaid(spec: &GraphSpec) -> String {
    let mut out = String::with_capacity(1024);
    out.push_str("flowchart TD\n");
    for node in &spec.nodes {
        let stores = if node.allowed_stores.is_empty() {
            "none".to_owned()
        } else {
            node.allowed_stores
                .iter()
                .map(|op| op.token())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let node_id = sanitize_mermaid_id(&node.id);
        let label = escape_mermaid_text(&node.label);
        let state = escape_mermaid_text(&node.user_visible_state);
        let _ = writeln!(
            out,
            "    {node_id}[\"{} ({label})\\n状态: {state}\\n数据: {stores}\"]",
            escape_mermaid_text(&node.id),
        );
    }
    for edge in &spec.edges {
        let from_id = sanitize_mermaid_id(&edge.from);
        let to_id = sanitize_mermaid_id(&edge.to);
        let mut caption = escape_mermaid_text(&edge.action);
        if !edge.guard.is_empty() {
            let _ = write!(caption, " [{}]", escape_mermaid_text(&edge.guard));
        }
        if !edge.store_effects.is_empty() {
            let eff = edge
                .store_effects
                .iter()
                .map(|op| op.token())
                .collect::<Vec<_>>()
                .join(", ");
            let _ = write!(caption, " / {eff}");
        }
        let _ = writeln!(out, "    {from_id} -->|\"{caption}\"| {to_id}");
    }
    out
}

fn sanitize_mermaid_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() || out.as_bytes()[0].is_ascii_digit() {
        out.insert(0, 'N');
    }
    out
}

fn escape_mermaid_text(raw: &str) -> String {
    raw.replace('"', "'").replace('\n', " ")
}
