//! CAP HTTP bind address and authentication mode — single source of truth
//! (ADR-0059, SD-09).
//!
//! Defaults are safe: loopback-only bind and fail-closed authentication
//! required unless an explicit loopback-only local-development opt-out is
//! selected for this process. Non-loopback + unauthenticated is refused in
//! every source combination; there is no hidden permissive path.

use std::net::{IpAddr, SocketAddr};

use serde_json::{json, Value};

use crate::config::AnaphaseConfig;

/// Protocol default: CAP HTTP is reachable only from the local machine.
pub const DEFAULT_CAP_HTTP_BIND: &str = "127.0.0.1";
/// Explicit IP-literal bind override (env wins over config file).
pub const ENV_CAP_HTTP_BIND: &str = "ANAPHASE_CAP_HTTP_BIND";
/// Explicit local-development unauthenticated mode (default off; loopback only).
pub const ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED: &str = "ANAPHASE_CAP_HTTP_ALLOW_UNAUTHENTICATED";

pub const ERR_BIND_INVALID: &str = "cap_http_bind_invalid";
pub const ERR_ALLOW_UNAUTH_INVALID: &str = "cap_http_allow_unauthenticated_invalid";
pub const ERR_NON_LOOPBACK_UNAUTH: &str = "cap_http_unauthenticated_non_loopback_refused";
pub const ERR_UP_LOCAL_DEV_NON_LOOPBACK: &str = "up_cap_http_local_dev_requires_loopback";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapHttpAuthMode {
    /// Normal mode: bound state requires a valid bearer; unbound state is 401.
    BearerWhenBound,
    /// Explicit local-development opt-out: loopback only, no bearer required.
    UnauthenticatedLocalDev,
}

impl CapHttpAuthMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BearerWhenBound => "bearer_when_bound",
            Self::UnauthenticatedLocalDev => "unauthenticated_local_dev",
        }
    }

    pub fn allows_unauthenticated(self) -> bool {
        matches!(self, Self::UnauthenticatedLocalDev)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCapHttp {
    pub bind: SocketAddr,
    pub loopback: bool,
    pub mode: CapHttpAuthMode,
}

impl ResolvedCapHttp {
    /// Startup WARN line for the explicit local-development mode. `None` in
    /// normal bearer mode — normal mode never claims to be paired or governed.
    pub fn warning(&self) -> Option<String> {
        self.mode.allows_unauthenticated().then(|| {
            format!(
                "WARN: CAP HTTP 本地开发模式：未鉴权 + 绑定 {}（仅 loopback；非安全配对，不代表已绑定或已受 Tuck 治理）",
                self.bind
            )
        })
    }

    /// Machine-readable auth status for `/v1/health`; deliberately separate
    /// from the Tuck-derived `governance` object.
    pub fn health_access_json(&self, bound: bool) -> Value {
        json!({
            "bind": self.bind.to_string(),
            "loopback": self.loopback,
            "mode": self.mode.as_str(),
            "bound": bound,
            "warning": self.warning(),
        })
    }
}

fn parse_bind_ip(cfg: &AnaphaseConfig, env_bind: Option<&str>) -> Result<IpAddr, String> {
    let raw = match env_bind {
        Some(value) => value.to_string(),
        None => cfg
            .cap_http_bind
            .clone()
            .unwrap_or_else(|| DEFAULT_CAP_HTTP_BIND.to_string()),
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{ERR_BIND_INVALID}: empty bind address"));
    }
    trimmed
        .parse::<IpAddr>()
        .map_err(|e| format!("{ERR_BIND_INVALID}: {trimmed:?} is not an IP literal: {e}"))
}

fn parse_allow_unauthenticated(
    cfg: &AnaphaseConfig,
    env_allow: Option<&str>,
) -> Result<bool, String> {
    match env_allow {
        None => Ok(cfg.cap_http_allow_unauthenticated),
        Some(value) => match value.trim().to_ascii_lowercase().as_str() {
            "1" | "true" => Ok(true),
            "0" | "false" => Ok(false),
            other => Err(format!(
                "{ERR_ALLOW_UNAUTH_INVALID}: expected 1/true/0/false, got {other:?}"
            )),
        },
    }
}

fn resolved_from_ip(
    cfg: &AnaphaseConfig,
    ip: IpAddr,
    allow_unauthenticated: bool,
) -> Result<ResolvedCapHttp, String> {
    let loopback = ip.is_loopback();
    if allow_unauthenticated && !loopback {
        return Err(format!(
            "{ERR_NON_LOOPBACK_UNAUTH}: unauthenticated CAP HTTP is only allowed on loopback, refusing bind {ip}"
        ));
    }
    Ok(ResolvedCapHttp {
        bind: SocketAddr::new(ip, cfg.cap_http_port),
        loopback,
        mode: if allow_unauthenticated {
            CapHttpAuthMode::UnauthenticatedLocalDev
        } else {
            CapHttpAuthMode::BearerWhenBound
        },
    })
}

/// Pure resolution with explicit override values (testable without mutating
/// process-global environment).
pub fn resolve_with_overrides(
    cfg: &AnaphaseConfig,
    env_bind: Option<&str>,
    env_allow_unauthenticated: Option<&str>,
) -> Result<ResolvedCapHttp, String> {
    let ip = parse_bind_ip(cfg, env_bind)?;
    let allow = parse_allow_unauthenticated(cfg, env_allow_unauthenticated)?;
    resolved_from_ip(cfg, ip, allow)
}

/// Production resolution for Anaphase: env > config > default.
pub fn resolve(cfg: &AnaphaseConfig) -> Result<ResolvedCapHttp, String> {
    let env_bind = std::env::var(ENV_CAP_HTTP_BIND).ok();
    let env_allow = std::env::var(ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED).ok();
    resolve_with_overrides(cfg, env_bind.as_deref(), env_allow.as_deref())
}

/// `up` policy: the main Anaphase process is explicitly started in the
/// loopback-only local-development mode. Non-loopback is refused before spawn;
/// `up` never silently starts a non-loopback unauthenticated server.
pub fn resolve_up_with_overrides(
    cfg: &AnaphaseConfig,
    env_bind: Option<&str>,
    env_allow_unauthenticated: Option<&str>,
) -> Result<ResolvedCapHttp, String> {
    let ip = parse_bind_ip(cfg, env_bind)?;
    // Validate an inherited opt-out value even though up's policy decides the
    // main process mode; invalid values fail closed rather than being ignored.
    let _ = parse_allow_unauthenticated(cfg, env_allow_unauthenticated)?;
    if !ip.is_loopback() {
        return Err(format!(
            "{ERR_UP_LOCAL_DEV_NON_LOOPBACK}: up starts the main Anaphase in loopback local-dev unauthenticated mode; refusing non-loopback bind {ip}"
        ));
    }
    resolved_from_ip(cfg, ip, true)
}

pub fn resolve_up_local_dev(cfg: &AnaphaseConfig) -> Result<ResolvedCapHttp, String> {
    let env_bind = std::env::var(ENV_CAP_HTTP_BIND).ok();
    let env_allow = std::env::var(ENV_CAP_HTTP_ALLOW_UNAUTHENTICATED).ok();
    resolve_up_with_overrides(cfg, env_bind.as_deref(), env_allow.as_deref())
}
