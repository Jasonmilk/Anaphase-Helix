//! **附属带的高度必须有上限**（2026-12-10 · 附录 M/N）。
//!
//! 由来：过程带与输入带各 6 行 ⇒ 合计 12 行压扁阅读区（截图实测）。
//! 判据：两带的 `FixedLines` 都 ≤ 上限；且过程带（附属）**不得**大于阅读区之外的主体预算。

use anaphase::ci144::server::make_manifest;
use anaphase::ci144::SlotConstraint;

fn fixed(g: &anaphase::ci144::GridDefinition, id: &str) -> u16 {
    g.rows
        .iter()
        .find(|r| r.id == id)
        .and_then(|r| match r.constraint {
            SlotConstraint::FixedLines(n) => Some(n),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{id} 必须是 FixedLines"))
}

#[test]
fn the_auxiliary_bands_do_not_eat_the_reading_area() {
    let m = make_manifest();
    let g = m.layout_hints.as_ref().and_then(|h| h.grid.as_ref()).expect("必须声明 grid");
    let process = fixed(g, "trajectory");
    let input = fixed(g, "chat");
    assert!(process <= 6, "过程带 {process} 行过高（上限 6）");
    assert!(input <= 4, "输入带 {input} 行过高（上限 4）");
    assert!(process + input <= 8, "两带合计 {} 行，超过 8 ⇒ 阅读区被压扁", process + input);
}
