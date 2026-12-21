//! Headless layout assertions shared by the Rune interaction suites.
//!
//! This is test tooling exported from the UI crate so integration tests can audit
//! the same real `ElementInfo` tree as unit tests; it performs no production work.

use rune::ElementInfo;

const EPSILON: f32 = 0.75;
const MAX_ISSUES: usize = 32;

/// Return deterministic, human-readable geometry violations for one rendered frame.
///
/// Enforces:
/// 1. Finite, non-negative `rect` and `visible` geometry inside the viewport;
/// 2. Text-box containment for BOTH single-line AND wrapped text (catches unbreakable
///    tokens / CJK / URLs overflowing their horizontal content box);
/// 3. Parent-box containment for visible text/controls inside non-scrolling ancestors
///    (catches elements bleeding outside cards, rows, or popovers);
/// 4. Disjoint visible siblings (interactive AND non-interactive text/labels/badges);
/// 5. Cross-tree disjointness across all visible rendered text nodes in the same
///    stacking plane (catches text colliding across separate flex containers).
#[must_use]
pub fn layout_violations(elements: &[ElementInfo], viewport: (f32, f32)) -> Vec<String> {
    let mut issues = Vec::new();
    for el in elements {
        if el.exiting || el.virtual_extent {
            continue;
        }
        for (name, rect) in [("rect", el.rect), ("visible", el.visible)] {
            if rect.iter().any(|v| !v.is_finite()) || rect[2] < 0.0 || rect[3] < 0.0 {
                issues.push(format!("{}: invalid {name} {rect:?}", el.path));
            }
        }
        if el.visible[2] > 0.0
            && el.visible[3] > 0.0
            && !rect_inside(el.visible, [0.0, 0.0, viewport.0, viewport.1])
        {
            issues.push(format!(
                "{}: visible rect {:?} escaped viewport {viewport:?}",
                el.path, el.visible
            ));
        }
        if let Some(size) = el.text_size {
            if size.iter().any(|v| !v.is_finite() || *v < 0.0) {
                issues.push(format!("{}: invalid text_size {size:?}", el.path));
                continue;
            }
            let text_box = if el.moving || el.flying {
                el.target
            } else {
                el.rect
            };
            let content = [
                (text_box[2] - el.inset[0] - el.inset[2]).max(0.0),
                (text_box[3] - el.inset[1] - el.inset[3]).max(0.0),
            ];
            let exceeds_x = size[0] > content[0] + EPSILON;
            let exceeds_y = size[1] > content[1] + EPSILON;
            if el.role == "text" && !el.text_cut {
                if !el.wrap && (exceeds_x || exceeds_y) {
                    issues.push(format!(
                        "{}: untruncated text {size:?} exceeds content {content:?} (truncate={} text_cut={} rect={:?} scale={} moving={})",
                        el.path, el.truncate, el.text_cut, el.rect, el.scale, el.moving
                    ));
                } else if el.wrap && exceeds_x {
                    issues.push(format!(
                        "{}: wrapped text width {:.1} exceeds content width {:.1} (rect={:?})",
                        el.path, size[0], content[0], el.rect
                    ));
                }
            }
        }
        if !el.exiting
            && !el.inert
            && !el.moving
            && !el.flying
            && !el.virtual_extent
            && el.opacity > 0.0
            && el.rect[2] > 0.0
            && el.rect[3] > 0.0
            && let Some(parent_idx) = el.parent
            && let Some(parent) = elements.get(parent_idx)
            && !parent.exiting
            && !parent.virtual_extent
            && parent.raised == el.raised
            && parent.rect[2] > 0.0
            && parent.rect[3] > 0.0
        {
            let horiz_ok = parent.scroll_axes[0]
                || (el.rect[0] >= parent.rect[0] - EPSILON
                    && el.rect[0] + el.rect[2] <= parent.rect[0] + parent.rect[2] + EPSILON);
            let vert_ok = parent.scroll_axes[1]
                || (el.rect[1] >= parent.rect[1] - EPSILON
                    && el.rect[1] + el.rect[3] <= parent.rect[1] + parent.rect[3] + EPSILON);
            if !(horiz_ok && vert_ok) {
                issues.push(format!(
                    "child escapes parent box: {} rect={:?} outside {} rect={:?}",
                    el.path, el.rect, parent.path, parent.rect
                ));
            }
        }
    }

    // 1. Direct sibling overlap: catches both interactive controls AND non-interactive
    //    text/badges colliding inside the same row/column.
    for (index, a) in elements.iter().enumerate() {
        if !auditable_leaf(a) {
            continue;
        }
        for b in elements.iter().skip(index + 1) {
            if auditable_leaf(b)
                && a.raised == b.raised
                && a.parent.is_some()
                && a.parent == b.parent
                && overlap_area(a.visible, b.visible) > 1.0
            {
                let kind = if a.focusable && b.focusable {
                    "interactive siblings overlap"
                } else {
                    "siblings overlap"
                };
                issues.push(format!(
                    "{kind}: {} {:?} vs {} {:?}",
                    a.path, a.visible, b.path, b.visible
                ));
            }
        }
    }

    // 2. Cross-tree rendered text overlap within the same stacking plane (`raised`),
    //    skipping ancestor/descendant pairs and transient animations.
    let visible_texts: Vec<usize> = elements
        .iter()
        .enumerate()
        .filter(|(_, el)| auditable_text(el))
        .map(|(idx, _)| idx)
        .collect();
    for (pos, &ia) in visible_texts.iter().enumerate() {
        let a = &elements[ia];
        for &ib in visible_texts.iter().skip(pos + 1) {
            let b = &elements[ib];
            if a.raised != b.raised
                || a.parent == b.parent
                || is_ancestor_of(elements, ia, ib)
                || is_ancestor_of(elements, ib, ia)
            {
                continue;
            }
            if overlap_area(a.visible, b.visible) > 2.0 {
                issues.push(format!(
                    "cross-tree text overlap: {} ({:?}) {:?} vs {} ({:?}) {:?}",
                    a.path, a.text, a.visible, b.path, b.text, b.visible
                ));
            }
        }
    }

    issues.truncate(MAX_ISSUES);
    issues
}

fn auditable_leaf(el: &ElementInfo) -> bool {
    (el.focusable
        || matches!(
            el.role,
            "text" | "button" | "menuitem" | "option" | "tab" | "textbox" | "icon"
        ))
        && !el.exiting
        && !el.inert
        && !el.moving
        && !el.flying
        && !el.virtual_extent
        && el.opacity > 0.0
        && el.visible[2] > 0.0
        && el.visible[3] > 0.0
}

fn auditable_text(el: &ElementInfo) -> bool {
    el.role == "text"
        && el.text.as_deref().is_some_and(|t| !t.trim().is_empty())
        && !el.exiting
        && !el.inert
        && !el.moving
        && !el.flying
        && !el.virtual_extent
        && el.opacity > 0.0
        && el.visible[2] > 1.0
        && el.visible[3] > 1.0
}

fn is_ancestor_of(elements: &[ElementInfo], anc: usize, mut node: usize) -> bool {
    while let Some(parent) = elements.get(node).and_then(|e| e.parent) {
        if parent == anc {
            return true;
        }
        if parent == node {
            break;
        }
        node = parent;
    }
    false
}

fn rect_inside(inner: [f32; 4], outer: [f32; 4]) -> bool {
    inner[0] >= outer[0] - EPSILON
        && inner[1] >= outer[1] - EPSILON
        && inner[0] + inner[2] <= outer[0] + outer[2] + EPSILON
        && inner[1] + inner[3] <= outer[1] + outer[3] + EPSILON
}

fn overlap_area(a: [f32; 4], b: [f32; 4]) -> f32 {
    let width = (a[0] + a[2]).min(b[0] + b[2]) - a[0].max(b[0]);
    let height = (a[1] + a[3]).min(b[1] + b[3]) - a[1].max(b[1]);
    width.max(0.0) * height.max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime, col, text};

    #[test]
    fn rune_reports_real_text_overflow_and_intentional_truncation() {
        let mut overflowing = Runtime::new(
            (),
            |_, _| {
                col().size(120.0, 40.0).child(
                    text("untruncated text that cannot fit its content box")
                        .key("long")
                        .w(40.0)
                        .single_line(),
                )
            },
            (120.0, 40.0),
            Env::new(true, 1.0),
        );
        overflowing.frame(0.0);
        let elements = overflowing.elements();
        let long = elements.iter().find(|el| el.key.as_deref() == Some("long"));
        assert!(long.and_then(|el| el.text_size).is_some());
        assert!(
            layout_violations(&elements, (120.0, 40.0))
                .iter()
                .any(|issue| issue.contains("untruncated text"))
        );

        let mut truncated = Runtime::new(
            (),
            |_, _| {
                col().size(120.0, 40.0).child(
                    text("truncated text that cannot fit its content box")
                        .key("long")
                        .w(40.0)
                        .single_line()
                        .truncate_fade(),
                )
            },
            (120.0, 40.0),
            Env::new(true, 1.0),
        );
        truncated.frame(0.0);
        let elements = truncated.elements();
        let long = elements
            .iter()
            .find(|el| el.key.as_deref() == Some("long"))
            .expect("text element");
        assert!(long.text_cut, "Rune should report actual truncation");
        assert!(
            !layout_violations(&elements, (120.0, 40.0))
                .iter()
                .any(|issue| issue.contains("untruncated text"))
        );
    }

    #[test]
    fn detects_interactive_sibling_overlap_but_not_parent_containment() {
        let mut parent = ElementInfo::stub("parent");
        parent.rect = [0.0, 0.0, 200.0, 100.0];
        parent.visible = parent.rect;
        let mut a = ElementInfo::stub("a");
        a.parent = Some(0);
        a.focusable = true;
        a.rect = [10.0, 10.0, 60.0, 30.0];
        a.visible = a.rect;
        let mut b = ElementInfo::stub("b");
        b.parent = Some(0);
        b.focusable = true;
        b.rect = [50.0, 20.0, 60.0, 30.0];
        b.visible = b.rect;
        let elements = vec![parent, a, b.clone()];
        assert!(
            layout_violations(&elements, (200.0, 100.0))
                .iter()
                .any(|issue| issue.contains("interactive siblings overlap"))
        );

        b.rect = [80.0, 20.0, 60.0, 30.0];
        b.visible = b.rect;
        let separated = vec![
            ElementInfo::stub("root"),
            elements[0].clone(),
            elements[1].clone(),
            b,
        ];
        assert!(
            !layout_violations(&separated, (200.0, 100.0))
                .iter()
                .any(|issue| issue.contains("interactive siblings overlap"))
        );
    }

    #[test]
    fn detects_wrapped_overflow_parent_escape_and_cross_tree_text_overlap() {
        let mut parent = ElementInfo::stub("card");
        parent.rect = [0.0, 0.0, 100.0, 40.0];
        parent.visible = parent.rect;

        let mut wrapped = ElementInfo::stub("wrapped-url");
        wrapped.parent = Some(0);
        wrapped.role = "text";
        wrapped.wrap = true;
        wrapped.text = Some("https://example.invalid/super-long-token".into());
        wrapped.text_size = Some([140.0, 16.0]);
        wrapped.rect = [0.0, 0.0, 120.0, 16.0];
        wrapped.visible = [0.0, 0.0, 100.0, 16.0];

        let mut col_b = ElementInfo::stub("col-b");
        col_b.rect = [0.0, 0.0, 200.0, 80.0];
        col_b.visible = col_b.rect;

        let mut other_text = ElementInfo::stub("other");
        other_text.parent = Some(2);
        other_text.role = "text";
        other_text.text = Some("碰撞标签".into());
        other_text.rect = [10.0, 0.0, 60.0, 16.0];
        other_text.visible = [10.0, 0.0, 60.0, 16.0];

        let issues = layout_violations(&[parent, wrapped, col_b, other_text], (200.0, 80.0));
        assert!(
            issues.iter().any(|i| i.contains("wrapped text width")),
            "expected wrapped overflow issue: {issues:?}"
        );
        assert!(
            issues
                .iter()
                .any(|i| i.contains("child escapes parent box")),
            "expected parent escape issue: {issues:?}"
        );
        assert!(
            issues.iter().any(|i| i.contains("cross-tree text overlap")),
            "expected cross-tree text overlap issue: {issues:?}"
        );
    }
}
