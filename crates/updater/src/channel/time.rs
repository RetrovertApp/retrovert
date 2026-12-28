//! Where a check's verification time comes from.
//!
//! Never the local clock alone. An attacker who can move it can make expired
//! metadata look current, so the time comes from the network and the check
//! runs against that or does not run at all. There is no fallback: a check
//! with no network time reports itself skipped and leaves trust state alone.
//!
//! The network's word is clamped, not taken whole: whoever serves the `Date`
//! header could otherwise move verification time backwards and present a
//! stale — still signed, since expired — chain as current. A check therefore
//! runs at the later of the reported time and the local clock, and the trust
//! state additionally refuses a time earlier than one already verified
//! against (see [`super::trust::Floor`]).

use std::sync::Arc;

use jiff::Timestamp;
use retrovert_tuf::{RoleName, cache_key, channel_base_url};
use sigstore_tuf::UpdaterConfig;

use super::error::{Error, Result};
use crate::transport::Transport;

/// Maximum tolerated divergence between the host's `Date` header and the local
/// wall clock.
///
/// A wider gap means either the local clock or the edge header is seriously
/// skewed. Skipping the check rather than taking `reported.max(local)` stops a
/// transiently fast clock or bogus header from pinning `Floor::verified_at` up
/// to the metadata's 90-day lifetime in the future and locking out updates once
/// clocks recover.
const MAX_CLOCK_SKEW_SECS: u64 = 24 * 60 * 60;

/// A verification time obtained from the network.
///
/// Constructing one is the claim that the instant did not come from the local
/// clock; nothing verifies against a bare [`Timestamp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkTime(Timestamp);

impl NetworkTime {
    /// The instant the network reported.
    #[must_use]
    pub fn new(at: Timestamp) -> Self {
        Self(at)
    }

    /// The instant itself.
    #[must_use]
    pub fn timestamp(&self) -> Timestamp {
        self.0
    }
}

/// A source of verification time.
pub trait Clock: Send + Sync {
    /// The current time as the network reports it, or `None` when the network
    /// could not be asked or reported a time outside the tolerated clock-skew
    /// bound. `None` skips the check; it never means "use the local clock".
    fn network_time(&self) -> Option<NetworkTime>;
}

/// The `Date` header of the metadata host serving a channel.
///
/// The header is worth something only because TLS authenticates the host that
/// sent it. A plaintext base URL is refused at construction, and the request
/// itself goes out over a transport that will not speak plaintext to a
/// redirect target either — otherwise a 302 to `http://` would hand back a
/// time nobody vouched for.
pub struct HostDate {
    transport: Arc<Transport>,
    base: String,
}

impl std::fmt::Debug for HostDate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostDate")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl HostDate {
    /// Take time from the host serving the channel at `base_url`.
    pub fn new(transport: Arc<Transport>, base_url: &str) -> Result<Self> {
        if !base_url.starts_with("https://") {
            return Err(Error::Insecure(base_url.to_string()));
        }
        Ok(Self {
            transport,
            base: channel_base_url(base_url),
        })
    }
}

impl Clock for HostDate {
    fn network_time(&self) -> Option<NetworkTime> {
        // The channel's own entry point, cache-busted the same way the refresh
        // busts it. Re-reading a file the refresh is about to read anyway costs
        // less than reaching for a second endpoint whose clock nobody pinned.
        let name = RoleName::Timestamp.file_name();
        let url = format!("{}{name}{}", self.base, cache_key(&name));
        let limit =
            usize::try_from(UpdaterConfig::default().timestamp_max_length).unwrap_or(usize::MAX);

        let date = self
            .transport
            .get_bounded_over_tls(&url, limit)
            .ok()?
            .date?;
        let reported = parse_http_date(&date)?;
        verification_time(reported, Timestamp::now()).map(NetworkTime::new)
    }
}

/// Parse the `Date` header's RFC 9110 IMF-fixdate form.
fn parse_http_date(value: &str) -> Option<Timestamp> {
    jiff::fmt::rfc2822::parse(value)
        .ok()
        .map(|zoned| zoned.timestamp())
}

/// The instant a check verifies against: the later of the host's word and the
/// local clock, provided the two agree within [`MAX_CLOCK_SKEW_SECS`].
///
/// Taking the later of the two means backdating a check within the skew window
/// needs the local clock moved as well as the `Date` header. Rejecting skew
/// beyond the bound fails closed without persisting a poisoned `verified_at`
/// far into the future.
fn verification_time(reported: Timestamp, local: Timestamp) -> Option<Timestamp> {
    if reported.as_second().abs_diff(local.as_second()) > MAX_CLOCK_SKEW_SECS {
        return None;
    }
    Some(reported.max(local))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_imf_fixdate_header_parses_to_its_instant() {
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some("1994-11-06T08:49:37Z".parse().unwrap())
        );
    }

    #[test]
    fn a_header_that_is_not_a_date_yields_no_time() {
        for bad in [
            "",
            "now",
            "2026-08-15T12:00:00Z",
            "Sun, 32 Nov 1994 08:49:37 GMT",
        ] {
            assert_eq!(parse_http_date(bad), None, "{bad:?} must not parse");
        }
    }

    #[test]
    fn a_reported_time_is_never_earlier_than_the_local_clock() {
        let earlier: Timestamp = "2026-08-15T12:00:00Z".parse().unwrap();
        let later: Timestamp = "2026-08-15T13:00:00Z".parse().unwrap();

        // A backdated Date is lifted to the local clock; an honest Date on a
        // slow local clock is taken as reported.
        assert_eq!(verification_time(earlier, later), Some(later));
        assert_eq!(verification_time(later, earlier), Some(later));
        assert_eq!(verification_time(later, later), Some(later));
    }

    #[test]
    fn excessive_clock_skew_in_either_direction_is_refused() {
        let base: Timestamp = "2026-08-15T12:00:00Z".parse().unwrap();
        let at_limit =
            Timestamp::from_second(base.as_second() + i64::try_from(MAX_CLOCK_SKEW_SECS).unwrap())
                .unwrap();
        let just_over = Timestamp::from_second(at_limit.as_second() + 1).unwrap();
        let way_ahead = Timestamp::from_second(base.as_second() + 60 * 24 * 60 * 60).unwrap();

        // Exact boundary is admitted; one second over is refused.
        assert_eq!(verification_time(base, at_limit), Some(at_limit));
        assert_eq!(verification_time(at_limit, base), Some(at_limit));
        assert_eq!(verification_time(base, just_over), None);
        assert_eq!(verification_time(just_over, base), None);

        // Neither a 60-day-fast local clock nor a 60-day-ahead edge header can
        // produce a verification time that would poison `verified_at`.
        assert_eq!(verification_time(base, way_ahead), None);
        assert_eq!(verification_time(way_ahead, base), None);
    }

    #[test]
    fn a_plaintext_host_is_refused_as_a_time_source() {
        let transport = Arc::new(Transport::new("/cache"));
        let err = HostDate::new(Arc::clone(&transport), "http://host/dev").unwrap_err();
        assert!(matches!(err, Error::Insecure(url) if url == "http://host/dev"));
        assert!(HostDate::new(transport, "https://host/dev").is_ok());
    }

    #[test]
    fn a_host_that_cannot_be_reached_yields_no_time_at_all() {
        // Port 1 on loopback refuses instantly, so this stays offline. The
        // answer that matters is that a failed request produces `None` and not
        // the local clock; the success branch needs a real TLS host and belongs
        // to the opt-in live test.
        let transport = Arc::new(Transport::new("/cache"));
        let time = HostDate::new(transport, "https://127.0.0.1:1/channel").unwrap();
        assert_eq!(time.network_time(), None);
    }
}
