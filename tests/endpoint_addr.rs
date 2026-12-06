//! **https 端点也要能被探**（2026-12-06）：`reasoning_endpoint = https://…` 时健康检查曾报
//! `bad endpoint`，而该端点**真能用**（chat 正常）⇒ 门把"能用的东西"报成坏的。
//! 用 IP 主机做判据 ⇒ 不依赖 DNS、离线可跑。

use anaphase::health::endpoint_addr;

#[test]
fn an_https_endpoint_resolves_to_a_socket() {
    assert_eq!(endpoint_addr("https://127.0.0.1/v1").map(|a| a.port()).ok(), Some(443));
    assert_eq!(endpoint_addr("http://127.0.0.1/v1").map(|a| a.port()).ok(), Some(80));
    assert_eq!(endpoint_addr("https://127.0.0.1:8443/v1").map(|a| a.port()).ok(), Some(8443));
    assert_eq!(endpoint_addr("grpc://127.0.0.1:60054").map(|a| a.port()).ok(), Some(60054));
}
