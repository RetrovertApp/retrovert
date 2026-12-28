#![allow(clippy::unwrap_used, clippy::expect_used)]

//! `pull` is how a machine that holds only the online keys learns what the
//! channel currently says.
//!
//! What it must not do is take the host's word for it: the bytes it writes are
//! the bytes the next `resign` signs over, so a host that could substitute them
//! could put anything into metadata clients accept. Every test here is either
//! that round trip working or that substitution being refused.

mod common;

use std::collections::BTreeMap;

use common::{
    CHANNEL, FakeHost, fetch_manifest, manifest_bytes, metadata_tag, now, online_only_workspace,
    read, refresh_with_sigstore_tuf, seeded_workspace, serve_channel, serve_dirs, write_manifest,
};
use jiff::{Span, Timestamp, ToSpan, tz::TimeZone};
use retrovert_publish::{
    Error, PullOptions, ReleaseHost, VersionFloor, Workspace, publish, pull, pull_with_options,
    resign,
};
use retrovert_tuf::RoleName;
use tempfile::TempDir;

fn after(base: Timestamp, span: Span) -> Timestamp {
    base.to_zoned(TimeZone::UTC)
        .checked_add(span)
        .unwrap()
        .timestamp()
}

/// A published channel and a job workspace holding only its root and the online
/// keys — what the scheduled re-sign job starts from.
fn channel_and_job(revision: &str) -> (TempDir, Workspace, TempDir, Workspace) {
    let (dir, published) = seeded_workspace();
    publish(&published, &write_manifest(dir.path(), revision), now()).unwrap();
    let (job_dir, job) = online_only_workspace(&read(&published, "root.json"));
    (dir, published, job_dir, job)
}

fn metadata_names(workspace: &Workspace) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(workspace.channel().metadata_dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_pulled_workspace_resigns_into_a_channel_a_client_accepts() {
    let (_dir, published, _job_dir, job) = channel_and_job("rev-1");
    let server = serve_channel(&published);
    let when = after(now(), 7.days());

    pull(&job, server.base_url(), when).unwrap();
    let report = resign(&job, when).unwrap();
    assert_eq!(
        report.roles[2].version, 3,
        "timestamp advances past the pull"
    );

    // The re-signed metadata is the job's; the generation's own assets never
    // left the release they were published to.
    let published_channel = published.channel();
    let live = serve_dirs(
        vec![
            job.channel().metadata_dir(),
            published_channel.targets_dir(),
        ],
        BTreeMap::new(),
    );
    let generation = retrovert_publish::verify(live.base_url(), &read(&job, "root.json"), when)
        .expect("the re-signed channel verifies from the root alone")
        .expect("the re-signed channel still names its generation");

    assert_eq!(generation.source_revision, "rev-1");
    assert_eq!(generation.version, 1);
}

#[test]
fn a_pull_takes_the_generation_the_channel_names_now() {
    let (dir, published, _job_dir, job) = channel_and_job("rev-1");
    let server = serve_channel(&published);

    pull(&job, server.base_url(), now()).unwrap();
    publish(&published, &write_manifest(dir.path(), "rev-2"), now()).unwrap();
    pull(&job, server.base_url(), now()).unwrap();

    let updater = refresh_with_sigstore_tuf(&job, now()).unwrap();
    let targets = updater.trusted().targets().unwrap();
    assert_eq!(targets.version, 3, "the second publish's targets");

    // The manifest itself lives with the publisher, so resolve it against a
    // namespace that serves the job's metadata over the published targets.
    let published_channel = published.channel();
    let live = serve_dirs(
        vec![
            job.channel().metadata_dir(),
            published_channel.targets_dir(),
        ],
        BTreeMap::new(),
    );
    let generation = retrovert_publish::verify(live.base_url(), &read(&job, "root.json"), now())
        .unwrap()
        .expect("the channel names the second generation");
    assert_eq!(generation.source_revision, "rev-2");
}

#[test]
fn a_pull_writes_nothing_when_the_channel_does_not_authenticate() {
    let (_dir, published, _job_dir, job) = channel_and_job("rev-1");

    // A host serving a timestamp whose signature no longer checks out is
    // indistinguishable, to everything but the root, from one that does.
    let mut tampered = read(&published, "timestamp.json");
    let flip = tampered
        .windows(5)
        .position(|w| w == b"\"sig\"")
        .expect("timestamp carries a signature")
        + 10;
    tampered[flip] ^= 0b0000_0001;
    let server = serve_dirs(
        vec![
            published.channel().metadata_dir(),
            published.channel().targets_dir(),
        ],
        BTreeMap::from([("timestamp.json".to_string(), tampered)]),
    );

    pull(&job, server.base_url(), now()).expect_err("a channel that fails to verify is not pulled");

    assert_eq!(
        metadata_names(&job),
        ["root.json"],
        "nothing a re-sign would sign over reaches the workspace"
    );
}

/// The job workspace outlives no run in CI, but it does within one: `pull`,
/// `resign`, and — if the publish is retried — `pull` again. By then the
/// workspace is a version ahead of the channel, and a pull that seeded its
/// trusted set from local state instead of the network would read that as the
/// channel rolling back and refuse.
#[test]
fn a_pull_reports_the_channel_not_what_the_workspace_last_signed() {
    let (_dir, published, _job_dir, job) = channel_and_job("rev-1");
    let server = serve_channel(&published);

    pull(&job, server.base_url(), now()).unwrap();
    resign(&job, now()).unwrap();

    pull(&job, server.base_url(), now()).expect("the channel is the authority, not the workspace");

    let updater = refresh_with_sigstore_tuf(&job, now()).unwrap();
    assert_eq!(
        updater.trusted().timestamp().unwrap().version,
        2,
        "the workspace is back on the version the channel actually serves"
    );
}

#[test]
fn the_cli_binary_refuses_to_pull_into_a_workspace_that_pins_no_root() {
    let dir = TempDir::new().unwrap();

    // Reaches no network: the root is read before the channel is contacted.
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_retrovert-publish"))
        .arg("pull")
        .arg(dir.path())
        .args([
            "--repo",
            "RetrovertApp/playback_plugins",
            "--channel",
            "dev",
        ])
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("no root here"), "{stderr}");
}

#[test]
fn a_pull_refuses_a_channel_that_has_already_lapsed() {
    let (_dir, published, _job_dir, job) = channel_and_job("rev-1");
    let server = serve_channel(&published);

    let err = pull(&job, server.base_url(), after(now(), 400.days())).unwrap_err();

    assert!(
        matches!(err, Error::Client(sigstore_tuf::Error::Expired { .. })),
        "{err}"
    );
    assert_eq!(
        metadata_names(&job),
        ["root.json"],
        "a channel that no longer verifies is not one to re-sign unattended"
    );
}

#[test]
fn a_pull_needs_the_workspace_to_pin_a_root() {
    let (_dir, published) = seeded_workspace();
    let server = serve_channel(&published);
    let dir = TempDir::new().unwrap();
    let job = Workspace::new(dir.path().join("job"));

    let err = pull(&job, server.base_url(), now()).unwrap_err();

    assert!(
        matches!(&err, Error::MissingRoot(path)
            if path.ends_with(RoleName::Root.file_name())),
        "{err}"
    );
}

#[test]
fn a_pull_writes_the_chain_under_the_names_the_channel_publishes() {
    let (_dir, published, _job_dir, job) = channel_and_job("rev-1");
    let server = serve_channel(&published);

    let report = pull(&job, server.base_url(), now()).unwrap();

    assert_eq!(
        report
            .written
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
        ["2.targets.json", "2.snapshot.json", "timestamp.json"],
    );
    assert_eq!(
        metadata_names(&job),
        [
            "2.snapshot.json",
            "2.targets.json",
            "root.json",
            "timestamp.json"
        ],
        "the root is what a pull verifies against, not something it replaces"
    );
    for (role, bytes) in [
        (RoleName::Targets, read(&published, "2.targets.json")),
        (RoleName::Snapshot, read(&published, "2.snapshot.json")),
        (RoleName::Timestamp, read(&published, "timestamp.json")),
    ] {
        let name = match role {
            RoleName::Timestamp => "timestamp.json".to_string(),
            _ => format!("2.{}", role.file_name()),
        };
        assert_eq!(read(&job, &name), bytes, "{name} is byte-exact");
    }
}

#[test]
fn a_manifest_is_never_fetched_by_a_pull() {
    let (_dir, published, _job_dir, job) = channel_and_job("rev-1");
    let server = serve_channel(&published);

    pull(&job, server.base_url(), now()).unwrap();

    let manifest_requests = server
        .requests()
        .into_iter()
        .filter(|r| r.contains("manifest.json"))
        .count();
    assert_eq!(
        manifest_requests, 0,
        "re-signing needs the chain, not the release set it names"
    );
}

#[test]
fn a_pulled_generation_survives_the_resign_that_follows_it() {
    let (_dir, published, _job_dir, job) = channel_and_job("rev-1");
    let server = serve_channel(&published);
    let when = after(now(), 7.days());

    pull(&job, server.base_url(), when).unwrap();
    resign(&job, when).unwrap();

    let mut updater = refresh_with_sigstore_tuf(&job, when).unwrap();
    let published_channel = published.channel();
    std::fs::create_dir_all(job.channel().targets_dir()).unwrap();
    for entry in std::fs::read_dir(published_channel.targets_dir()).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(
            entry.path(),
            job.channel().targets_dir().join(entry.file_name()),
        )
        .unwrap();
    }
    assert_eq!(fetch_manifest(&mut updater, when), manifest_bytes("rev-1"));
}

#[test]
fn a_pull_refuses_a_channel_rolled_back_below_the_version_floor() {
    let (_dir, published, _job_dir, job) = channel_and_job("rev-1");
    let server = serve_channel(&published);

    // Channel currently serves v2 for targets/snapshot/timestamp.
    let floor = VersionFloor {
        targets: 2,
        snapshot: 2,
        timestamp: 3,
    };
    let err = pull_with_options(
        &job,
        server.base_url(),
        now(),
        PullOptions {
            floor: Some(floor),
            recover: None,
        },
    )
    .unwrap_err();

    assert!(
        matches!(
            err,
            Error::VersionRollback {
                role: RoleName::Timestamp,
                version: 2,
                floor: 3
            }
        ),
        "{err}"
    );
    assert_eq!(
        metadata_names(&job),
        ["root.json"],
        "a rolled-back chain must not be written to the workspace"
    );
}

fn staged_timestamp_channel(
    published: &Workspace,
    staged_bytes: &[u8],
) -> (TempDir, common::TestServer, FakeHost) {
    let staged_dir = TempDir::new().unwrap();
    common::copy_dir(&published.channel().metadata_dir(), staged_dir.path());
    std::fs::remove_file(staged_dir.path().join("timestamp.json")).unwrap();
    std::fs::write(
        staged_dir.path().join("timestamp.json.incoming"),
        staged_bytes,
    )
    .unwrap();

    let server = serve_dirs(vec![staged_dir.path().to_path_buf()], BTreeMap::new());
    let host = FakeHost::default();
    let tag = metadata_tag();
    host.ensure_release(&tag, true).unwrap();
    host.put_asset(&tag, "timestamp.json.incoming", staged_bytes)
        .unwrap();
    (staged_dir, server, host)
}

#[test]
fn a_pull_recovers_and_promotes_a_verified_staged_timestamp_when_canonical_is_missing() {
    let (_dir, published, _job_dir, job) = channel_and_job("rev-1");

    let staged_bytes = read(&published, "timestamp.json");
    let (_staged_dir, server, host) = staged_timestamp_channel(&published, &staged_bytes);
    let tag = metadata_tag();

    // Without recovery, pull fails because timestamp.json is 404.
    pull(&job, server.base_url(), now()).expect_err("missing timestamp fails without recovery");

    // With recovery, pull verifies timestamp.json.incoming, promotes it on the
    // host, and writes canonical timestamp.json into the workspace.
    let report = pull_with_options(
        &job,
        server.base_url(),
        now(),
        PullOptions {
            floor: Some(VersionFloor {
                targets: 2,
                snapshot: 2,
                timestamp: 2,
            }),
            recover: Some((&host, CHANNEL)),
        },
    )
    .unwrap();

    assert!(report.recovered);
    assert_eq!(host.assets(&tag), ["timestamp.json"]);
    assert_eq!(read(&job, "timestamp.json"), staged_bytes);
}

#[test]
fn a_pull_refuses_to_promote_a_tampered_or_rolled_back_staged_timestamp() {
    let (_dir, published, _job_dir, job) = channel_and_job("rev-1");
    let valid_ts = read(&published, "timestamp.json");

    // Case 1: tampered signature on timestamp.json.incoming.
    let mut tampered = valid_ts.clone();
    let flip = tampered.windows(5).position(|w| w == b"\"sig\"").unwrap() + 10;
    tampered[flip] ^= 0x01;

    let (_staged_dir, server, host) = staged_timestamp_channel(&published, &tampered);
    let tag = metadata_tag();

    pull_with_options(
        &job,
        server.base_url(),
        now(),
        PullOptions {
            floor: None,
            recover: Some((&host, CHANNEL)),
        },
    )
    .expect_err("tampered staged timestamp must not be promoted");
    assert_eq!(
        host.assets(&tag),
        ["timestamp.json.incoming"],
        "unverified staged asset must remain unpromoted"
    );

    // Case 2: valid signature, but rolled back below floor.
    let (_staged_dir2, server2, host2) = staged_timestamp_channel(&published, &valid_ts);
    let err = pull_with_options(
        &job,
        server2.base_url(),
        now(),
        PullOptions {
            floor: Some(VersionFloor {
                targets: 2,
                snapshot: 2,
                timestamp: 99,
            }),
            recover: Some((&host2, CHANNEL)),
        },
    )
    .unwrap_err();
    assert!(matches!(err, Error::VersionRollback { .. }), "{err}");
    assert_eq!(
        host2.assets(&tag),
        ["timestamp.json.incoming"],
        "rolled-back staged asset must not be promoted"
    );
    assert_eq!(metadata_names(&job), ["root.json"]);
}

#[test]
fn version_floor_round_trips_merges_and_rejects_unknown_fields() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("floor.json");
    let floor = VersionFloor {
        targets: 5,
        snapshot: 6,
        timestamp: 7,
    };
    floor.write(&path).unwrap();
    assert_eq!(VersionFloor::read(&path).unwrap(), floor);

    let merged = floor.merge_max(VersionFloor {
        targets: 8,
        snapshot: 4,
        timestamp: 7,
    });
    assert_eq!(
        merged,
        VersionFloor {
            targets: 8,
            snapshot: 6,
            timestamp: 7,
        }
    );

    // Unknown/misspelled keys or a multi-channel map must fail rather than
    // silently deserializing as zeros.
    for bad in [
        r#"{"timestmap": 10}"#,
        r#"{"dev": {"targets": 5, "snapshot": 6, "timestamp": 7}}"#,
    ] {
        let bad_path = dir.path().join("bad-floor.json");
        std::fs::write(&bad_path, bad).unwrap();
        assert!(
            VersionFloor::read(&bad_path).is_err(),
            "{bad} must be rejected"
        );
    }
}

#[test]
fn cli_publish_and_resign_write_the_updated_version_floor() {
    let dir = TempDir::new().unwrap();
    let workspace = Workspace::new(dir.path().join("channel"));
    let manifest_path = write_manifest(dir.path(), "rev-1");
    let floor_path = dir.path().join("floor.json");
    let cli = || std::process::Command::new(env!("CARGO_BIN_EXE_retrovert-publish"));

    assert!(
        cli()
            .arg("init")
            .arg(workspace.path())
            .status()
            .unwrap()
            .success()
    );
    assert!(
        cli()
            .arg("publish")
            .arg(workspace.path())
            .arg(&manifest_path)
            .arg("--write-floor")
            .arg(&floor_path)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(
        VersionFloor::read(&floor_path).unwrap(),
        VersionFloor {
            targets: 2,
            snapshot: 2,
            timestamp: 2,
        }
    );

    assert!(
        cli()
            .arg("resign")
            .arg(workspace.path())
            .arg("--write-floor")
            .arg(&floor_path)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(
        VersionFloor::read(&floor_path).unwrap(),
        VersionFloor {
            targets: 3,
            snapshot: 3,
            timestamp: 3,
        }
    );
}
