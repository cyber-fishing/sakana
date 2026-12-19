//! Headless layout assertions shared by the Rune interaction suites.
//!
//! This is test tooling exported from the UI crate so integration tests can audit
//! the same real `ElementInfo` tree as unit tests; it performs no production work.

use rune::ElementInfo;

const EPSILON: f32 = 0.75;
const MAX_ISSUES: usize = 32;

/// Return deterministic, human-readable geometry violations for one rendered frame.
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
            let exceeds = [
                size[0] > content[0] + EPSILON,
                size[1] > content[1] + EPSILON,
            ];
            if el.role == "text" && !el.wrap && !el.text_cut && (exceeds[0] || exceeds[1]) {
                issues.push(format!(
                    "{}: untruncated text {size:?} exceeds content {content:?} (truncate={} text_cut={} rect={:?} scale={} moving={})",
                    el.path, el.truncate, el.text_cut, el.rect, el.scale, el.moving
                ));
            }
        }
    }

    // Parent/child containment is intentional. Only compare visible interactive
    // siblings at rest; raised overlays and inert background controls are excluded.
    for (index, a) in elements.iter().enumerate() {
        if !auditable_control(a) {
            continue;
        }
        for b in elements.iter().skip(index + 1) {
            if auditable_control(b)
                && a.parent.is_some()
                && a.parent == b.parent
                && overlap_area(a.visible, b.visible) > 1.0
            {
                issues.push(format!(
                    "interactive siblings overlap: {} {:?} vs {} {:?}",
                    a.path, a.visible, b.path, b.visible
                ));
            }
        }
    }
    issues.truncate(MAX_ISSUES);
    issues
}

fn auditable_control(el: &ElementInfo) -> bool {
    el.focusable
        && !el.exiting
        && !el.inert
        && !el.raised
        && !el.moving
        && !el.flying
        && !el.virtual_extent
        && el.opacity > 0.0
        && el.visible[2] > 0.0
        && el.visible[3] > 0.0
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
}
