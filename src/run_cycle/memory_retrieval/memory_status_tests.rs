//! `memory_status_line` 的三态判据：**没配 ≠ 查到 0 条**（曾经同形）。

    use super::memory_status_line;

    /// 三态分列：**没配 ≠ 查到 0 条**。这条判据的存在理由就是它们曾经同形。
    #[test]
    fn unconfigured_and_empty_are_not_the_same_line() {
        assert_eq!(
            memory_status_line(false, 0, None),
            "unreachable(not-configured)",
            "没配不许写成 0 条"
        );
        assert_eq!(
            memory_status_line(true, 0, None),
            "reachable(nodes=0)",
            "配了但空 ⇒ 是可达的空，不是不可达"
        );
        assert_eq!(
            memory_status_line(true, 7, None),
            "reachable(nodes=7)"
        );
        assert_eq!(
            memory_status_line(true, 0, Some("timeout")),
            "unreachable(error=timeout)",
            "失败要说原因"
        );
        // 反样本：没配时**无论**计数多少，都不得出现 reachable
        assert!(!memory_status_line(false, 5, None).contains("reachable(nodes"));
    }
