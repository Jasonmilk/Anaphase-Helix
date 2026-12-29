//! Deployment-layer safety-audit adapter for the existing `SafetyAdapter`
//! contract. No audit backend lives in this repo; the endpoint is supplied by
//! the environment (ANAPHASE_SAFETY_AUDIT_URL) and a missing endpoint is
//! fail-closed: `audit` returns Err, which `safety_gate` turns into a Block.
//!
//! Contract: POST {"action":"execute","content":"<tool>"} -> 2xx JSON
//! {"allow":true|false}; any transport error, non-2xx status or malformed body
//! is an unavailable audit (Err), never a silent allow.

use crate::adapters::SafetyAdapter;
use async_trait::async_trait;
use serde::Deserialize;
use std::time::Duration;

pub const SAFETY_AUDIT_URL_ENV: &str = "ANAPHASE_SAFETY_AUDIT_URL";

#[derive(Deserialize)]
struct AuditReply {
    allow: bool,
}

pub struct HttpSafetyAudit {
    client: reqwest::Client,
    url: Option<String>,
}

impl HttpSafetyAudit {
    pub fn from_env() -> Self {
        Self::new(std::env::var(SAFETY_AUDIT_URL_ENV).ok())
    }

    pub fn new(url: Option<String>) -> Self {
        let url = url.map(|u| u.trim().trim_end_matches('/').to_string()).filter(|u| !u.is_empty());
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .pool_max_idle_per_host(0)
            .no_proxy()
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self { client, url }
    }
}

#[async_trait]
impl SafetyAdapter for HttpSafetyAudit {
    async fn audit(&self, action: &str, content: &str) -> Result<bool, String> {
        let url = self.url.as_ref().ok_or_else(|| {
            format!("safety audit endpoint not configured ({SAFETY_AUDIT_URL_ENV} is unset)")
        })?;
        let resp = self.client
            .post(url)
            .json(&serde_json::json!({ "action": action, "content": content }))
            .send()
            .await
            .map_err(|e| format!("safety audit unreachable: {e}"))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!("safety audit returned HTTP {}", status.as_u16()));
        }
        let reply: AuditReply = serde_json::from_str(&text)
            .map_err(|e| format!("safety audit invalid response: {e}"))?;
        Ok(reply.allow)
    }
}
#[cfg(test)]
mod tests {
    use super::HttpSafetyAudit;
    use crate::adapters::SafetyAdapter;

    #[tokio::test]
    async fn unconfigured_audit_is_an_error_not_an_allow() {
        let audit = HttpSafetyAudit::new(None);
        let err = audit.audit("execute", "numbers").await.unwrap_err();
        assert!(err.contains("not configured"), "err={err}");
    }
}
