//! The release host a channel is served from.
//!
//! [`ReleaseHost`] is the seam: the rules that make a publish safe — what order
//! files land in, and that replacing a name never destroys the old bytes before
//! the new ones exist — are host-independent, so they stay testable without a
//! network. [`GitHubReleases`] is the one real implementation.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use crate::error::{Error, Result};

/// Environment variables a token is read from, in order.
const TOKEN_VARS: [&str; 2] = ["GH_TOKEN", "GITHUB_TOKEN"];

/// Suffix an asset is uploaded under while it is being swapped in.
const STAGING_SUFFIX: &str = ".incoming";

/// Page size requested when listing release assets (GitHub's maximum).
const ASSETS_PER_PAGE: usize = 100;

/// Upper bound on asset pages to guard against a broken server looping forever.
const MAX_ASSET_PAGES: usize = 1_000;

/// How many times to attempt renaming a staged asset over a deleted name.
const RENAME_MAX_ATTEMPTS: u32 = 5;

/// Initial backoff between rename retries (doubled on each attempt).
const DEFAULT_RETRY_DELAY: Duration = Duration::from_millis(200);

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const RECV_RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
const RECV_BODY_TIMEOUT: Duration = Duration::from_secs(60);
const GLOBAL_TIMEOUT: Duration = Duration::from_secs(120);

/// A GitHub repository, `owner/name`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    owner: String,
    name: String,
}

impl Repo {
    /// The account the repository belongs to.
    #[must_use]
    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// The repository name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl FromStr for Repo {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        let malformed = || Error::MalformedRepo(s.to_string());
        let (owner, name) = s.split_once('/').ok_or_else(malformed)?;
        if owner.is_empty() || name.is_empty() || name.contains('/') {
            return Err(malformed());
        }
        Ok(Self {
            owner: owner.to_string(),
            name: name.to_string(),
        })
    }
}

impl fmt::Display for Repo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

/// Upper bound on bytes read when downloading a staged metadata asset by ID.
const MAX_STAGED_ASSET_BYTES: u64 = 1024 * 1024;

/// A host that serves a channel's files as named assets on named releases.
pub trait ReleaseHost {
    /// Create `tag`'s release unless it already exists.
    fn ensure_release(&self, tag: &str, prerelease: bool) -> Result<()>;

    /// Publish `bytes` under `name`, replacing whatever that name held.
    fn put_asset(&self, tag: &str, name: &str, bytes: &[u8]) -> Result<()>;

    /// Fetch the asset ID and exact bytes of a staged `{name}.incoming` copy
    /// when `name` is absent on `tag`'s release.
    ///
    /// Returns `Ok(None)` if `name` already exists or no staged copy is present.
    fn fetch_staged_asset(&self, tag: &str, name: &str) -> Result<Option<(u64, Vec<u8>)>>;

    /// Promote the specific staged asset `staged_id` to `name` when `name` is
    /// absent on `tag`'s release.
    ///
    /// Returns `Ok(true)` if `staged_id` was promoted, or `Ok(false)` if
    /// `name` already exists or `staged_id` is no longer the staged asset.
    fn promote_staged_asset(&self, tag: &str, name: &str, staged_id: u64) -> Result<bool>;
}

/// Releases in a GitHub repository, reached over the REST API.
pub struct GitHubReleases {
    repo: Repo,
    token: String,
    api: String,
    uploads: String,
    agent: ureq::Agent,
    retry_delay: Duration,
}

impl GitHubReleases {
    /// Address `repo`'s releases on github.com, authenticating with `token`.
    pub fn new(repo: Repo, token: impl Into<String>) -> Self {
        Self::with_endpoints(
            repo,
            token,
            "https://api.github.com",
            "https://uploads.github.com",
        )
    }

    /// Address `repo`'s releases on a deployment that serves the API and the
    /// upload endpoint from somewhere other than github.com.
    ///
    /// Both are given because GitHub splits them: uploads do not go to the API
    /// host. A trailing separator on either is dropped, since paths are joined
    /// onto them with one of their own.
    pub fn with_endpoints(
        repo: Repo,
        token: impl Into<String>,
        api: impl Into<String>,
        uploads: impl Into<String>,
    ) -> Self {
        Self {
            repo,
            token: token.into(),
            api: origin(api),
            uploads: origin(uploads),
            agent: agent(),
            retry_delay: DEFAULT_RETRY_DELAY,
        }
    }

    /// Override the initial backoff between retries of a staged asset rename.
    #[must_use]
    pub fn with_retry_delay(mut self, delay: Duration) -> Self {
        self.retry_delay = delay;
        self
    }

    /// Address `repo`'s releases with the token in `GH_TOKEN` or `GITHUB_TOKEN`.
    pub fn from_env(repo: Repo) -> Result<Self> {
        let token = TOKEN_VARS
            .iter()
            .find_map(|var| std::env::var(var).ok().filter(|t| !t.is_empty()))
            .ok_or(Error::MissingToken)?;
        Ok(Self::new(repo, token))
    }

    /// The repository being published to.
    #[must_use]
    pub fn repo(&self) -> &Repo {
        &self.repo
    }

    fn release_id(&self, tag: &str) -> Result<Option<u64>> {
        let url = format!(
            "{}/repos/{}/releases/tags/{}",
            self.api,
            self.repo,
            encode_segment(tag)
        );
        let (status, body) = self.send(Method::Get, &url, None)?;
        if status == 404 {
            return Ok(None);
        }
        let body = expect_ok(Method::Get, &url, status, body)?;
        parse_release_id(&body)
            .map(Some)
            .ok_or_else(|| Error::Host {
                method: "GET",
                url,
                message: "response was not a release".to_string(),
            })
    }

    /// List every asset on `release_id`, paginating through GitHub's asset
    /// endpoint so rolling metadata releases with more than one page of
    /// historical files still see `timestamp.json`.
    fn list_assets(&self, release_id: u64) -> Result<Vec<(String, u64)>> {
        let mut assets = Vec::new();
        for page in 1..=MAX_ASSET_PAGES {
            let url = format!(
                "{}/repos/{}/releases/{release_id}/assets?per_page={ASSETS_PER_PAGE}&page={page}",
                self.api, self.repo
            );
            let (status, body) = self.send(Method::Get, &url, None)?;
            let body = expect_ok(Method::Get, &url, status, body)?;
            let page_assets = parse_assets(&body).ok_or_else(|| Error::Host {
                method: "GET",
                url: url.clone(),
                message: "response was not an asset list".to_string(),
            })?;
            let count = page_assets.len();
            assets.extend(page_assets);
            if count < ASSETS_PER_PAGE {
                return Ok(assets);
            }
        }
        Err(Error::Host {
            method: "GET",
            url: format!(
                "{}/repos/{}/releases/{release_id}/assets",
                self.api, self.repo
            ),
            message: format!("release asset list exceeded {MAX_ASSET_PAGES} pages"),
        })
    }

    fn upload_asset(&self, release_id: u64, name: &str, bytes: &[u8]) -> Result<u64> {
        let url = format!(
            "{}/repos/{}/releases/{release_id}/assets?name={}",
            self.uploads,
            self.repo,
            encode_segment(name)
        );
        let (status, body) = self.send(
            Method::Post,
            &url,
            Some(Payload {
                content_type: "application/octet-stream",
                bytes,
            }),
        )?;
        let body = expect_ok(Method::Post, &url, status, body)?;
        serde_json::from_str(&body)
            .ok()
            .as_ref()
            .and_then(id_of)
            .ok_or_else(|| Error::Host {
                method: "POST",
                url,
                message: "upload response carried no asset id".to_string(),
            })
    }

    fn delete_asset(&self, asset_id: u64) -> Result<()> {
        let url = format!(
            "{}/repos/{}/releases/assets/{asset_id}",
            self.api, self.repo
        );
        let (status, body) = self.send(Method::Delete, &url, None)?;
        // A concurrent delete is the outcome this call wanted anyway.
        if status == 404 {
            return Ok(());
        }
        expect_ok(Method::Delete, &url, status, body).map(drop)
    }

    /// Rename a staged asset over the canonical name, retrying transient
    /// failures because the previous canonical asset has already been deleted.
    fn rename_asset_with_retry(&self, release_id: u64, asset_id: u64, name: &str) -> Result<()> {
        let url = format!(
            "{}/repos/{}/releases/assets/{asset_id}",
            self.api, self.repo
        );
        let body = serde_json::json!({ "name": name }).to_string();
        let staging = format!("{name}{STAGING_SUFFIX}");
        let mut delay = self.retry_delay;

        for attempt in 0..RENAME_MAX_ATTEMPTS {
            let result = self.send(
                Method::Patch,
                &url,
                Some(Payload {
                    content_type: "application/json",
                    bytes: body.as_bytes(),
                }),
            );
            let is_last = attempt + 1 == RENAME_MAX_ATTEMPTS;
            match result {
                Ok((status, _response)) if (200..300).contains(&status) => return Ok(()),
                Ok((404, response)) if attempt > 0 => {
                    // A prior attempt may have succeeded on the server before a
                    // transport error or timeout cut off the response. GitHub
                    // preserves an asset's ID across rename, so checking
                    // `== Some(asset_id)` ensures this exact staged asset landed.
                    let assets = self.list_assets(release_id)?;
                    if find_asset_id(&assets, name) == Some(asset_id)
                        && find_asset_id(&assets, &staging).is_none()
                    {
                        return Ok(());
                    }
                    return expect_ok(Method::Patch, &url, 404, response).map(drop);
                }
                Ok((status, _)) if is_retryable_status(status) && !is_last => {}
                Ok((status, response)) => {
                    return expect_ok(Method::Patch, &url, status, response).map(drop);
                }
                Err(err) if is_last => return Err(err),
                Err(_) => {}
            }
            if !delay.is_zero() {
                std::thread::sleep(delay);
                delay = delay.saturating_mul(2);
            }
        }
        unreachable!("RENAME_MAX_ATTEMPTS is non-zero")
    }

    fn download_asset(&self, asset_id: u64) -> Result<Vec<u8>> {
        let url = format!(
            "{}/repos/{}/releases/assets/{asset_id}",
            self.api, self.repo
        );
        let mut response = self.send_raw(Method::Get, &url, "application/octet-stream", None)?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let body = response.body_mut().read_to_string().unwrap_or_default();
            return expect_ok(Method::Get, &url, status, body).map(|_| Vec::new());
        }
        let bytes = response
            .body_mut()
            .with_config()
            .limit(MAX_STAGED_ASSET_BYTES.saturating_add(1))
            .read_to_vec()
            .map_err(|e| Error::Host {
                method: "GET",
                url: url.clone(),
                message: e.to_string(),
            })?;
        if bytes.len() as u64 > MAX_STAGED_ASSET_BYTES {
            return Err(Error::Host {
                method: "GET",
                url,
                message: format!("staged asset exceeds {MAX_STAGED_ASSET_BYTES} bytes"),
            });
        }
        Ok(bytes)
    }

    fn release_assets(&self, tag: &str) -> Result<(u64, Vec<(String, u64)>)> {
        let release_id = self.release_id(tag)?.ok_or_else(|| Error::MissingRelease {
            repo: self.repo.to_string(),
            tag: tag.to_string(),
        })?;
        let assets = self.list_assets(release_id)?;
        Ok((release_id, assets))
    }

    fn send(
        &self,
        method: Method,
        url: &str,
        payload: Option<Payload<'_>>,
    ) -> Result<(u16, String)> {
        let mut response = self.send_raw(method, url, "application/vnd.github+json", payload)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(|e| Error::Host {
                method: method.as_str(),
                url: url.to_string(),
                message: e.to_string(),
            })?;
        Ok((status, body))
    }

    fn send_raw(
        &self,
        method: Method,
        url: &str,
        accept: &str,
        payload: Option<Payload<'_>>,
    ) -> Result<ureq::http::Response<ureq::Body>> {
        let fault = |e: &dyn fmt::Display| Error::Host {
            method: method.as_str(),
            url: url.to_string(),
            message: e.to_string(),
        };

        let mut request = ureq::http::Request::builder()
            .method(method.as_str())
            .uri(url)
            .header("authorization", format!("Bearer {}", self.token))
            .header("accept", accept)
            .header("x-github-api-version", "2022-11-28");
        if let Some(payload) = &payload {
            request = request.header("content-type", payload.content_type);
        }
        let request = request
            .body(payload.map_or(&[][..], |p| p.bytes))
            .map_err(|e| fault(&e))?;

        self.agent.run(request).map_err(|e| fault(&e))
    }
}

impl ReleaseHost for GitHubReleases {
    fn ensure_release(&self, tag: &str, prerelease: bool) -> Result<()> {
        if self.release_id(tag)?.is_some() {
            return Ok(());
        }
        let url = format!("{}/repos/{}/releases", self.api, self.repo);
        let body = serde_json::json!({
            "tag_name": tag,
            "name": tag,
            "prerelease": prerelease,
        })
        .to_string();
        let (status, response) = self.send(
            Method::Post,
            &url,
            Some(Payload {
                content_type: "application/json",
                bytes: body.as_bytes(),
            }),
        )?;
        // Another publisher winning the create race leaves the release this call
        // wanted, so the 422 it gets back is success.
        if status == 422 && self.release_id(tag)?.is_some() {
            return Ok(());
        }
        expect_ok(Method::Post, &url, status, response).map(drop)
    }

    /// GitHub has no atomic asset replacement, so a name already in use is
    /// swapped rather than overwritten: the new bytes go up under a staging name
    /// first, and only then is the old asset dropped and the staged one renamed
    /// over it. That keeps the window where the published name resolves to
    /// nothing down to a single rename call instead of a whole upload — and if
    /// the process dies inside that window, the bytes are still on the release
    /// under the staging name for recovery or the next run to clear.
    fn put_asset(&self, tag: &str, name: &str, bytes: &[u8]) -> Result<()> {
        let (release_id, assets) = self.release_assets(tag)?;

        let staging = format!("{name}{STAGING_SUFFIX}");
        if let Some(abandoned) = find_asset_id(&assets, &staging) {
            self.delete_asset(abandoned)?;
        }

        let Some(published) = find_asset_id(&assets, name) else {
            self.upload_asset(release_id, name, bytes)?;
            return Ok(());
        };
        let staged = self.upload_asset(release_id, &staging, bytes)?;
        self.delete_asset(published)?;
        self.rename_asset_with_retry(release_id, staged, name)
    }

    fn fetch_staged_asset(&self, tag: &str, name: &str) -> Result<Option<(u64, Vec<u8>)>> {
        let (_release_id, assets) = self.release_assets(tag)?;
        if find_asset_id(&assets, name).is_some() {
            return Ok(None);
        }
        let staging = format!("{name}{STAGING_SUFFIX}");
        let Some(staged_id) = find_asset_id(&assets, &staging) else {
            return Ok(None);
        };
        let bytes = self.download_asset(staged_id)?;
        Ok(Some((staged_id, bytes)))
    }

    fn promote_staged_asset(&self, tag: &str, name: &str, staged_id: u64) -> Result<bool> {
        let (release_id, assets) = self.release_assets(tag)?;
        if find_asset_id(&assets, name).is_some() {
            return Ok(false);
        }
        let staging = format!("{name}{STAGING_SUFFIX}");
        if find_asset_id(&assets, &staging) != Some(staged_id) {
            return Ok(false);
        }
        self.rename_asset_with_retry(release_id, staged_id, name)?;
        Ok(true)
    }
}

/// Extract a release's `id` from a GitHub release response, rejecting bodies
/// that are not a release object.
fn parse_release_id(body: &str) -> Option<u64> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    id_of(&value)
}

/// Parse one page of `GET /repos/{owner}/{repo}/releases/{id}/assets`.
fn parse_assets(body: &str) -> Option<Vec<(String, u64)>> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    value
        .as_array()?
        .iter()
        .map(|a| Some((a["name"].as_str()?.to_string(), id_of(a)?)))
        .collect()
}

fn find_asset_id(assets: &[(String, u64)], name: &str) -> Option<u64> {
    assets
        .iter()
        .find(|(asset, _)| asset == name)
        .map(|(_, id)| *id)
}

fn is_retryable_status(status: u16) -> bool {
    matches!(status, 408 | 422 | 429 | 500..=599)
}

#[derive(Clone, Copy)]
enum Method {
    Get,
    Post,
    Patch,
    Delete,
}

impl Method {
    fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
        }
    }
}

struct Payload<'a> {
    content_type: &'static str,
    bytes: &'a [u8],
}

/// The HTTP agent every request in this crate goes out through, publishing to a
/// host or reading back from one.
pub(crate) fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(concat!("retrovert-publish/", env!("CARGO_PKG_VERSION")))
        // Statuses are read, not thrown: 404 and 422 are ordinary answers here.
        .http_status_as_error(false)
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_recv_response(Some(RECV_RESPONSE_TIMEOUT))
        .timeout_recv_body(Some(RECV_BODY_TIMEOUT))
        .timeout_global(Some(GLOBAL_TIMEOUT))
        .build()
        .into()
}

fn id_of(value: &serde_json::Value) -> Option<u64> {
    value["id"].as_u64()
}

/// An endpoint with no trailing separator, so joining a path onto it cannot
/// double up.
fn origin(endpoint: impl Into<String>) -> String {
    let mut endpoint = endpoint.into();
    endpoint.truncate(endpoint.trim_end_matches('/').len());
    endpoint
}

fn expect_ok(method: Method, url: &str, status: u16, body: String) -> Result<String> {
    if (200..300).contains(&status) {
        return Ok(body);
    }
    Err(Error::Host {
        method: method.as_str(),
        url: url.to_string(),
        message: format!("HTTP {status}: {}", body.trim()),
    })
}

/// Percent-encode one URL path segment or query value.
///
/// Release tags carry a `/` (`dev/v1`), which is a path separator to the API
/// unless it is escaped.
fn encode_segment(segment: &str) -> String {
    use std::fmt::Write;

    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(byte as char);
            }
            _ => {
                let _ = write!(encoded, "%{byte:02X}");
            }
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repo_reference_is_owner_and_name() {
        let repo: Repo = "RetrovertApp/playback_plugins".parse().unwrap();
        assert_eq!(repo.owner(), "RetrovertApp");
        assert_eq!(repo.name(), "playback_plugins");
        assert_eq!(repo.to_string(), "RetrovertApp/playback_plugins");

        for bad in ["", "playback_plugins", "/name", "owner/", "a/b/c"] {
            assert!(bad.parse::<Repo>().is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn a_tag_with_a_slash_survives_the_api_path() {
        assert_eq!(encode_segment("dev/v1"), "dev%2Fv1");
        assert_eq!(
            encode_segment("dev/channel-metadata"),
            "dev%2Fchannel-metadata"
        );
        assert_eq!(encode_segment("3.snapshot.json"), "3.snapshot.json");
    }

    #[test]
    fn an_asset_page_reports_the_assets_it_carries() {
        let assets = parse_assets(
            &serde_json::json!([
                { "id": 11, "name": "timestamp.json" },
                { "id": 12, "name": "2.snapshot.json" },
            ])
            .to_string(),
        )
        .unwrap();
        assert_eq!(find_asset_id(&assets, "timestamp.json"), Some(11));
        assert_eq!(find_asset_id(&assets, "2.snapshot.json"), Some(12));
        assert_eq!(find_asset_id(&assets, "root.json"), None);
    }

    #[test]
    fn an_empty_asset_page_carries_none() {
        let assets = parse_assets("[]").unwrap();
        assert_eq!(find_asset_id(&assets, "timestamp.json"), None);
    }

    #[test]
    fn a_body_that_is_not_a_release_or_asset_list_is_rejected() {
        for body in [
            "<html>not the api</html>",
            "{}",
            &serde_json::json!({ "id": "seven" }).to_string(),
        ] {
            assert!(parse_release_id(body).is_none(), "{body} must not parse");
        }
        for body in [
            "<html>not the api</html>",
            "{}",
            &serde_json::json!([{ "name": "x.json" }]).to_string(),
            &serde_json::json!([{ "id": 1 }]).to_string(),
        ] {
            assert!(parse_assets(body).is_none(), "{body} must not parse");
        }
    }

    #[test]
    fn the_http_agent_configures_explicit_timeouts() {
        let agent = agent();
        let timeouts = agent.config().timeouts();
        assert_eq!(timeouts.connect, Some(CONNECT_TIMEOUT));
        assert_eq!(timeouts.recv_response, Some(RECV_RESPONSE_TIMEOUT));
        assert_eq!(timeouts.recv_body, Some(RECV_BODY_TIMEOUT));
        assert_eq!(timeouts.global, Some(GLOBAL_TIMEOUT));
    }

    #[test]
    fn an_endpoint_keeps_no_trailing_separator() {
        for given in ["https://api.github.com", "https://api.github.com/"] {
            assert_eq!(origin(given), "https://api.github.com");
        }
        assert_eq!(origin("https://host/api///"), "https://host/api");
    }

    #[test]
    fn a_failing_status_carries_the_body_into_the_error() {
        let err = expect_ok(Method::Post, "https://host/x", 422, "{\"m\":1}".into()).unwrap_err();
        let rendered = err.to_string();
        assert!(rendered.contains("POST"), "{rendered}");
        assert!(rendered.contains("422"), "{rendered}");
        assert!(rendered.contains("{\"m\":1}"), "{rendered}");
    }
}
