//! 2026-12-03 契约增补（`observe_only` / `effect`）的正反样本。
//! 独立文件：`security_gate.rs` 是文件不是目录，`mod` 会解析到不存在的子目录。

use super::*;

    /* 2026-12-03：两面各自可证伪——observe_only ⇒ 只记录；缺省/收紧 ⇒ 必须拦。 */
    #[test]
    fn observe_mode_records_without_blocking() {
        let body = r#"{"decision":"reject","effect":"Deny","observe_only":true,"reason":"Deny rule=deny-scrape"}"#;
        let v = verdict_for(200, body);
        assert!(v.permits(), "observe_only=true 不得拦：{v:?}");
        assert!(matches!(v, GateVerdict::Observed(_)), "必须具名 Observed：{v:?}");
    }

    #[test]
    fn strict_mode_blocks_on_reject() {
        let body = r#"{"decision":"reject","effect":"Deny","observe_only":false,"reason":"Deny rule=deny-scrape"}"#;
        let v = verdict_for(200, body);
        assert!(!v.permits(), "observe_only=false 必须拦：{v:?}");
        assert!(matches!(v, GateVerdict::Reject(_)), "必须成 Reject：{v:?}");
    }

    #[test]
    fn a_gate_without_the_field_keeps_its_decision() {
        let body = r#"{"decision":"reject","reason":"policy"}"#;
        let v = verdict_for(200, body);
        assert!(!v.permits(), "缺字段时 reject 仍要拦：{v:?}");
    }
