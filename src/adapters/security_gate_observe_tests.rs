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

    /* 2026-12-30（SD-01）：观察态只是 2xx 响应体的属性。401/403/5xx 即使响应体
     * 自称 observe_only:true，也绝不能被降级成 Observed（Observed 会 permits）。 */
    #[test]
    fn error_statuses_are_never_observed_even_with_an_observe_body() {
        let body = r#"{"decision":"reject","effect":"Deny","observe_only":true,"reason":"Deny"}"#;
        let unauthenticated = verdict_for(401, body);
        assert!(
            matches!(unauthenticated, GateVerdict::AuthFailure { kind: GateAuthFailureKind::Unauthenticated, .. }),
            "got {unauthenticated:?}"
        );
        assert!(!unauthenticated.permits());
        let insufficient = verdict_for(403, body);
        assert!(
            matches!(insufficient, GateVerdict::AuthFailure { kind: GateAuthFailureKind::InsufficientScope, .. }),
            "got {insufficient:?}"
        );
        assert!(!insufficient.permits());
        let unavailable = verdict_for(503, body);
        assert!(matches!(unavailable, GateVerdict::GateUnavailable(_)), "got {unavailable:?}");
        assert!(!unavailable.permits());
    }
