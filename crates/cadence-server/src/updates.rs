//! Checks the project's GitHub releases for a version newer than the running one.

use cadence_core::Result;
use cadence_net::MediaHttpClient;
use chrono::Utc;
use serde::Serialize;
use serde_json::Value;

pub const REPOSITORY: &str = "mewshiam/cadence";

#[derive(Clone, Debug, Serialize)]
pub struct UpdateCheck {
    pub current: String,
    pub latest: Option<String>,
    pub available: bool,
    pub url: Option<String>,
    pub notes: Option<String>,
    pub published_at: Option<String>,
    pub checked_at: String,
    /// Why nothing could be found, when that happened.
    pub message: Option<String>,
}

/// `left` newer than `right`, comparing the numeric parts of versions such as
/// `0.2.0` or `v0.3.1`.
pub fn is_newer(left: &str, right: &str) -> bool {
    let parts = |version: &str| -> Vec<u64> {
        version
            .trim_start_matches('v')
            .split(|c: char| !c.is_ascii_digit())
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .collect()
    };
    let (left, right) = (parts(left), parts(right));
    for index in 0..left.len().max(right.len()) {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        if a != b {
            return a > b;
        }
    }
    false
}

/// Ask GitHub for the latest release. Network failures are reported in the result.
pub async fn check(client: &MediaHttpClient, current: &str) -> UpdateCheck {
    let url = format!("https://api.github.com/repos/{REPOSITORY}/releases/latest");
    let mut result = UpdateCheck {
        current: current.to_string(),
        latest: None,
        available: false,
        url: None,
        notes: None,
        published_at: None,
        checked_at: Utc::now().to_rfc3339(),
        message: None,
    };
    let release: Result<Value> = async {
        let url = url::Url::parse(&url).map_err(|e| cadence_core::Error::Internal(e.to_string()))?;
        let response = client
            .get(&url)
            .await?
            .error_for_status()
            .map_err(|e| cadence_core::Error::Network(e.to_string()))?;
        response
            .json::<Value>()
            .await
            .map_err(|_| cadence_core::Error::Network("invalid release answer".into()))
    }
    .await;
    match release {
        Ok(release) => {
            let tag = release["tag_name"].as_str().unwrap_or_default().to_string();
            result.latest = (!tag.is_empty()).then_some(tag);
            result.url = release["html_url"].as_str().map(str::to_string);
            result.notes = release["body"].as_str().map(str::to_string);
            result.published_at = release["published_at"].as_str().map(str::to_string);
            result.available = result
                .latest
                .as_deref()
                .is_some_and(|latest| is_newer(latest, current));
        }
        Err(error) => {
            result.message = Some(format!("GitHub could not be reached: {error}"));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_numerically() {
        assert!(is_newer("0.3.0", "0.2.10"));
        assert!(is_newer("v1.0", "0.9.9"));
        assert!(!is_newer("0.2.0", "0.2.0"));
        assert!(!is_newer("0.2", "0.2.1"));
    }
}
