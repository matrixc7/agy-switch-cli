use crate::error::{CliError, CliResult};
use crate::oauth::registry::{normalize_client_key, sanitize_key_for_log, OAuthClientConfig};

pub const UNIFIED_CLIENT_KEY: &str = "antigravity_unified";
pub const UNIFIED_CLIENT_ID: &str =
    "884354919052-36trc1jjb3tguiac32ov6cod268c5blh.apps.googleusercontent.com";
pub const UNIFIED_CLIENT_SECRET: &str = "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";

/// Initial OAuth scope requested during `agy 1.6.0+` Unified OAuth consent (`flexible-api`).
pub const UNIFIED_FLEXIBLE_SCOPE: &str = "https://www.googleapis.com/auth/flexible-api";
/// Downscoped `scope` passed during unified authorization code exchange to obtain OIDC identity.
pub const UNIFIED_EXCHANGE_SCOPE: &str = "openid https://www.googleapis.com/auth/userinfo.email";
/// Downscoped `scope` passed during unified `refresh_token` identity refreshes (`ScopeSet("identity")`).
pub const UNIFIED_IDENTITY_REFRESH_SCOPE: &str =
    "openid https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile";

pub fn is_unified_client_key(key: &str) -> bool {
    normalize_client_key(key) == UNIFIED_CLIENT_KEY
}

pub fn default_unified_request_scopes() -> Vec<String> {
    vec![UNIFIED_FLEXIBLE_SCOPE.to_string()]
}

pub fn default_unified_required_scopes() -> Vec<String> {
    vec!["openid".to_string()]
}

pub fn builtin_unified_client(required_override: Option<Vec<String>>) -> OAuthClientConfig {
    OAuthClientConfig {
        key: UNIFIED_CLIENT_KEY.to_string(),
        label: "Antigravity Unified".to_string(),
        client_id: UNIFIED_CLIENT_ID.to_string(),
        client_secret: UNIFIED_CLIENT_SECRET.to_string(),
        is_builtin: true,
        is_unified: true,
        request_scopes: default_unified_request_scopes(),
        required_scopes: required_override.unwrap_or_else(default_unified_required_scopes),
    }
}

/// Unified grants authorized for `flexible-api` satisfy downscoped identity/consumer checks.
pub fn unified_scopes_satisfy_all(granted: &[String]) -> bool {
    granted
        .iter()
        .any(|s| s.trim().eq_ignore_ascii_case(UNIFIED_FLEXIBLE_SCOPE))
}

pub fn exchange_scope_for_client(client: &OAuthClientConfig) -> Option<&'static str> {
    client.is_unified.then_some(UNIFIED_EXCHANGE_SCOPE)
}

pub fn refresh_scope_for_client(client: &OAuthClientConfig) -> Option<&'static str> {
    client.is_unified.then_some(UNIFIED_IDENTITY_REFRESH_SCOPE)
}

pub fn auth_method_for_client(client: &OAuthClientConfig, inherit: Option<&str>) -> Option<String> {
    inherit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| client.is_unified.then(|| "consumer".to_string()))
}

/// Fail closed when a unified token is paired with a legacy (non-unified) OAuth client.
pub fn validate_unified_token_client_compat(
    is_unified_token: bool,
    client: &OAuthClientConfig,
) -> CliResult<()> {
    if is_unified_token && !client.is_unified {
        return Err(CliError::auth(
            "oauth_client_mismatch",
            format!(
                "Unified OAuth token (`unified: true`) cannot be refreshed or bound with legacy client '{}'. Use `--client {}` instead.",
                sanitize_key_for_log(&client.key),
                UNIFIED_CLIENT_KEY
            ),
        ));
    }
    Ok(())
}
