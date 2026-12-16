//! Cookie sessions, the CSRF check and the per-address rate limit.

use std::collections::HashMap;
use std::future::Future;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use cadence_core::{Actor, Error};
use cadence_core::Session;
use chrono::{DateTime, Utc};

use crate::{app::App, error::ApiError};

pub const SESSION_COOKIE: &str = "cadence_session";
pub const CSRF_HEADER: &str = "x-csrf-token";

/// How many sign-in and setup attempts one address may make per window.
pub const AUTH_ATTEMPTS: usize = 5;
pub const AUTH_WINDOW: Duration = Duration::from_secs(60);

/// The signed-in user of a request. Every unsafe method must carry the session's CSRF
/// token in the `X-CSRF-Token` header.
pub struct Auth {
    pub actor: Actor,
    pub token: String,
    pub csrf_token: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

impl FromRequestParts<std::sync::Arc<App>> for Auth {
    type Rejection = ApiError;

    fn from_request_parts(
        parts: &mut Parts,
        state: &std::sync::Arc<App>,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        async move {
            let token = cookie_value(&parts.headers, SESSION_COOKIE).ok_or(Error::Unauthenticated)?;
            let session = state
                .storage
                .session_for_token(&token)
                .await?
                .ok_or(Error::Unauthenticated)?;
            if is_unsafe(&parts.method) && !csrf_matches(&parts.headers, &session.csrf_token) {
                return Err(Error::PermissionDenied("missing or invalid CSRF token".into()).into());
            }
            let actor = state.storage.actor_for_session(&session).await?;
            Ok(Self {
                actor,
                token: session.token,
                csrf_token: session.csrf_token,
                expires_at: session.expires_at,
            })
        }
    }
}

fn is_unsafe(method: &axum::http::Method) -> bool {
    !matches!(
        *method,
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    )
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let mut difference = (a.len() ^ b.len()) as u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        difference |= x ^ y;
    }
    difference == 0
}

fn csrf_matches(headers: &axum::http::HeaderMap, expected: &str) -> bool {
    headers
        .get(CSRF_HEADER)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|given| constant_time_eq(given, expected))
}

/// The value of a cookie, or `None` when the header or the cookie is missing.
pub fn cookie_value(headers: &axum::http::HeaderMap, name: &str) -> Option<String> {
    let header = headers.get(axum::http::header::COOKIE)?.to_str().ok()?;
    header.split(';').find_map(|pair| {
        let (key, value) = pair.trim().split_once('=')?;
        (key == name).then(|| value.to_string())
    })
}

/// `Set-Cookie` for a new session.
pub fn session_cookie(token: &str, expires: DateTime<Utc>) -> String {
    let max_age = (expires - Utc::now()).num_seconds().max(0);
    format!("{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}")
}

/// `Set-Cookie` that ends the session in the browser.
pub fn clear_cookie() -> String {
    format!("{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0")
}

/// Sliding-window limit per client address.
#[derive(Default)]
pub struct RateLimiter {
    attempts: Mutex<HashMap<IpAddr, Vec<Instant>>>,
}

impl RateLimiter {
    /// Record an attempt and return `false` when the address had `limit` attempts
    /// within `window`.
    pub fn allow(&self, address: IpAddr, limit: usize, window: Duration) -> bool {
        let mut attempts = self
            .attempts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if attempts.len() > 10_000 {
            attempts.clear();
        }
        let now = Instant::now();
        let entry = attempts.entry(address).or_default();
        entry.retain(|at| now.duration_since(*at) < window);
        if entry.len() >= limit {
            return false;
        }
        entry.push(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderMap;

    #[test]
    fn cookies_and_csrf_tokens_are_read() {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::COOKIE,
            "other=1; cadence_session=tok; x=2".parse().unwrap(),
        );
        assert_eq!(
            cookie_value(&headers, SESSION_COOKIE).as_deref(),
            Some("tok")
        );
        assert_eq!(cookie_value(&headers, "missing"), None);
        headers.insert(CSRF_HEADER, "abc".parse().unwrap());
        assert!(csrf_matches(&headers, "abc"));
        assert!(!csrf_matches(&headers, "abd"));
        assert!(!csrf_matches(&headers, ""));
    }

    #[test]
    fn the_rate_limiter_counts_attempts_per_address() {
        let limiter = RateLimiter::default();
        let address: IpAddr = "127.0.0.1".parse().unwrap();
        assert!(limiter.allow(address, 2, Duration::from_secs(60)));
        assert!(limiter.allow(address, 2, Duration::from_secs(60)));
        assert!(!limiter.allow(address, 2, Duration::from_secs(60)));
        let other: IpAddr = "127.0.0.2".parse().unwrap();
        assert!(limiter.allow(other, 2, Duration::from_secs(60)));
    }
}
