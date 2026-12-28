//! The `retrovert-publish` command-line entry point.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use jiff::Timestamp;
use retrovert_publish::{
    GitHubReleases, KeySet, PullOptions, Repo, Result, RootKeys, SignedRole, VersionFloor,
    Workspace, check, init, keys, publish, pull_with_options, remote, resign, verify,
};
use retrovert_tuf::KeyPair;

#[derive(Debug, Parser)]
#[command(name = "retrovert-publish", version, about, long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Generate one signing key, for a root holder to keep.
    Keygen(KeygenArgs),

    /// Create a channel in an empty directory.
    Init(InitArgs),

    /// Publish a release-set manifest as the channel's next generation.
    Publish(PublishArgs),

    /// Re-sign the channel's expiries with its online keys, naming the same
    /// generation.
    Resign(ResignArgs),

    /// Replace a workspace's channel metadata with what the live channel
    /// serves, verified against the root the workspace pins.
    Pull(PullArgs),

    /// Fetch and verify a live channel's current generation over HTTPS.
    Verify(VerifyArgs),

    /// Verify a workspace's own channel offline, against the root it carries.
    Check(CheckArgs),
}

/// Where a workspace's channel is served from. Both flags or neither: without
/// them a command only touches the local workspace.
#[derive(Debug, Args)]
struct HostArgs {
    /// GitHub repository hosting the channel.
    #[arg(long, value_name = "OWNER/NAME", requires = "channel")]
    repo: Option<Repo>,

    /// Channel name the releases are tagged under, e.g. `dev`.
    #[arg(long, value_name = "NAME", requires = "repo")]
    channel: Option<String>,
}

impl HostArgs {
    /// The host and channel to publish to, if this run publishes at all.
    fn resolve(&self) -> Result<Option<(GitHubReleases, &str)>> {
        let (Some(repo), Some(channel)) = (&self.repo, &self.channel) else {
            return Ok(None);
        };
        Ok(Some((GitHubReleases::from_env(repo.clone())?, channel)))
    }
}

#[derive(Debug, Args)]
struct KeygenArgs {
    /// Where the PKCS#8 PEM private key is written, owner-only.
    private: PathBuf,

    /// Where the TUF public key object is written. Defaults to the private
    /// key's path with a `.pub.json` extension — the only half that travels.
    #[arg(long, value_name = "FILE")]
    public: Option<PathBuf>,

    /// Overwrite an existing private or public key file.
    #[arg(long)]
    force: bool,
}

/// How the channel's `root` role is keyed.
///
/// With no flags the root key is generated here and stored in the workspace,
/// which is a disposable channel's whole custody story. The flags are the
/// ceremony: the role is described by public keys generated elsewhere, and the
/// private halves in the room sign the root this writes.
#[derive(Debug, Args)]
struct RootArgs {
    /// A public key the `root` role authorizes. Repeat once per holder.
    #[arg(long = "root-key", value_name = "FILE", requires = "sign_with")]
    keys: Vec<PathBuf>,

    /// How many root signatures a client must see. Defaults to all authorized
    /// keys, so a threshold is never lower than it looks by omission.
    #[arg(long = "root-threshold", value_name = "N", requires = "keys")]
    threshold: Option<u32>,

    /// A private root key present to sign with. Repeat once per key in the
    /// room; at least `--root-threshold` of them.
    #[arg(long = "root-sign-with", value_name = "FILE", requires = "keys")]
    sign_with: Vec<PathBuf>,
}

impl RootArgs {
    /// How the root is keyed, reading whatever key files were named.
    fn resolve(&self) -> Result<RootKeys> {
        if self.keys.is_empty() {
            return Ok(RootKeys::Generated(KeyPair::generate()?));
        }
        let authorized = self
            .keys
            .iter()
            .map(|path| keys::read_public_key(path))
            .collect::<Result<Vec<_>>>()?;
        let signing = self
            .sign_with
            .iter()
            .map(|path| keys::read_private_key(path))
            .collect::<Result<Vec<_>>>()?;
        // Omitting the threshold authorizes nothing weaker than the key list:
        // a root that quietly needs one of three signatures is the mistake this
        // default exists to make impossible.
        let threshold = self
            .threshold
            .unwrap_or_else(|| u32::try_from(authorized.len()).unwrap_or(u32::MAX));
        Ok(RootKeys::Held {
            authorized,
            threshold,
            signing,
        })
    }
}

#[derive(Debug, Args)]
struct InitArgs {
    /// Workspace to create: `repository/` is publishable, `keys/` is not.
    dir: PathBuf,

    /// Initialize even if the directory already has contents.
    #[arg(long)]
    force: bool,

    #[command(flatten)]
    root: RootArgs,

    #[command(flatten)]
    host: HostArgs,
}

#[derive(Debug, Args)]
struct PublishArgs {
    /// Workspace holding the channel and its signing keys.
    dir: PathBuf,

    /// The release-set manifest to publish.
    manifest: PathBuf,

    #[command(flatten)]
    host: HostArgs,

    /// Stop after publishing this many assets, short of the commit point. Runs
    /// the channel's failed-publish drill against the real host.
    #[arg(long, value_name = "N")]
    stop_after: Option<usize>,

    /// Write the new online version floor as JSON after publishing succeeds.
    #[arg(long, value_name = "FILE")]
    write_floor: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct ResignArgs {
    /// Workspace holding the channel and its online signing keys. The root key
    /// takes no part in a re-sign and need not be present.
    dir: PathBuf,

    #[command(flatten)]
    host: HostArgs,

    /// Write the new online version floor as JSON after re-signing succeeds.
    #[arg(long, value_name = "FILE")]
    write_floor: Option<PathBuf>,
}

/// Which channel to read, for a command that only reads and so needs no
/// credential.
#[derive(Debug, Args)]
struct ChannelArgs {
    /// GitHub repository hosting the channel.
    #[arg(long, value_name = "OWNER/NAME")]
    repo: Repo,

    /// Channel name the releases are tagged under, e.g. `dev`.
    #[arg(long, value_name = "NAME")]
    channel: String,
}

#[derive(Debug, Args)]
struct PullArgs {
    /// Workspace whose channel metadata is replaced. Its `root.json` is what
    /// the pulled chain has to verify against.
    dir: PathBuf,

    #[command(flatten)]
    channel: ChannelArgs,

    /// JSON file containing minimum online role versions to enforce.
    #[arg(long, value_name = "FILE")]
    floor: Option<PathBuf>,

    /// Minimum `targets` metadata version to accept.
    #[arg(long, value_name = "N")]
    min_targets: Option<u64>,

    /// Minimum `snapshot` metadata version to accept.
    #[arg(long, value_name = "N")]
    min_snapshot: Option<u64>,

    /// Minimum `timestamp` metadata version to accept.
    #[arg(long, value_name = "N")]
    min_timestamp: Option<u64>,

    /// If `timestamp.json` is missing on the release host, verify
    /// `timestamp.json.incoming` against the pinned root and promote it.
    /// Requires `GH_TOKEN` or `GITHUB_TOKEN`.
    #[arg(long)]
    recover: bool,
}

#[derive(Debug, Args)]
struct CheckArgs {
    /// Workspace whose channel is read. Nothing here reaches a network, which
    /// is what makes this the check a root ceremony can run.
    dir: PathBuf,
}

#[derive(Debug, Args)]
struct VerifyArgs {
    /// The channel's base URL.
    base_url: String,

    /// The root metadata to trust, and nothing beyond it.
    root: PathBuf,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("retrovert-publish: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: &Cli) -> Result<()> {
    match &cli.command {
        Command::Keygen(args) => run_keygen(args),
        Command::Init(args) => run_init(args),
        Command::Publish(args) => run_publish(args),
        Command::Resign(args) => run_resign(args),
        Command::Pull(args) => run_pull(args),
        Command::Verify(args) => run_verify(args),
        Command::Check(args) => run_check(args),
    }
}

fn run_publish(args: &PublishArgs) -> Result<()> {
    let workspace = Workspace::new(&args.dir);
    let report = publish(&workspace, &args.manifest, Timestamp::now())?;

    println!("channel:  {}", workspace.channel().path().display());
    for path in &report.written {
        println!("  wrote   {}", path.display());
    }
    println!(
        "release:  v{} (revision {})",
        report.version, report.source_revision
    );
    println!("generation: {}", report.generation_id);

    if let Some((host, channel)) = args.host.resolve()? {
        let manifest_bytes = read(&args.manifest)?;
        let mut pushed = Vec::new();
        let outcome = remote::push_generation(
            &host,
            channel,
            &report,
            &manifest_bytes,
            args.stop_after,
            &mut pushed,
        );
        report_push(host.repo(), channel, &pushed, &outcome);
        outcome?;
    }
    if let Some(floor_path) = &args.write_floor {
        VersionFloor::from_roles(&report.roles).write(floor_path)?;
    }
    Ok(())
}

fn run_resign(args: &ResignArgs) -> Result<()> {
    let workspace = Workspace::new(&args.dir);
    let report = resign(&workspace, Timestamp::now())?;

    println!("channel:  {}", workspace.channel().path().display());
    for path in &report.written {
        println!("  wrote   {}", path.display());
    }
    report_expiries(&report.roles);

    if let Some((host, channel)) = args.host.resolve()? {
        let mut pushed = Vec::new();
        let outcome = remote::push_metadata(&host, channel, &report.written, &mut pushed);
        report_push(host.repo(), channel, &pushed, &outcome);
        outcome?;
    }
    if let Some(floor_path) = &args.write_floor {
        VersionFloor::from_roles(&report.roles).write(floor_path)?;
    }
    Ok(())
}

fn run_pull(args: &PullArgs) -> Result<()> {
    let workspace = Workspace::new(&args.dir);
    let base_url = remote::base_url(&args.channel.repo, &args.channel.channel);

    let mut floor = match &args.floor {
        Some(path) => Some(VersionFloor::read(path)?),
        None => None,
    };
    if args.min_targets.is_some() || args.min_snapshot.is_some() || args.min_timestamp.is_some() {
        let cli_floor = VersionFloor {
            targets: args.min_targets.unwrap_or(0),
            snapshot: args.min_snapshot.unwrap_or(0),
            timestamp: args.min_timestamp.unwrap_or(0),
        };
        floor = Some(match floor {
            Some(existing) => existing.merge_max(cli_floor),
            None => cli_floor,
        });
    }

    let host = if args.recover {
        Some(GitHubReleases::from_env(args.channel.repo.clone())?)
    } else {
        None
    };
    let options = PullOptions {
        floor,
        recover: host.as_ref().map(|h| {
            (
                h as &dyn retrovert_publish::ReleaseHost,
                args.channel.channel.as_str(),
            )
        }),
    };
    let report = pull_with_options(&workspace, &base_url, Timestamp::now(), options)?;

    println!("channel:  {base_url}");
    if report.recovered {
        println!("recovered: promoted verified timestamp.json.incoming");
    }
    for path in &report.written {
        println!("  wrote   {}", path.display());
    }
    report_expiries(&report.roles);
    Ok(())
}

fn run_keygen(args: &KeygenArgs) -> Result<()> {
    let key = KeyPair::generate()?;
    let public_path = args
        .public
        .clone()
        .unwrap_or_else(|| args.private.with_extension("pub.json"));

    if same_destination(&args.private, &public_path) {
        return Err(retrovert_publish::Error::SameKeyPaths(args.private.clone()));
    }
    if !args.force && std::fs::symlink_metadata(&public_path).is_ok() {
        return Err(retrovert_publish::Error::KeyExists(public_path));
    }

    if args.force {
        keys::overwrite_private_key(&args.private, &key)?;
        keys::overwrite_public_key(&public_path, &key.public())?;
    } else {
        keys::write_private_key(&args.private, &key)?;
        keys::write_public_key(&public_path, &key.public())?;
    }

    println!("key id:   {}", key.key_id()?);
    println!("private:  {}", args.private.display());
    println!("public:   {}", public_path.display());
    #[cfg(not(unix))]
    println!("warning:  this platform has no owner-only enforcement; restrict that file yourself");
    Ok(())
}

/// Whether `a` and `b` address the same destination file (including via
/// non-canonical spelling like `./k.pem` vs `k.pem`).
fn same_destination(a: &std::path::Path, b: &std::path::Path) -> bool {
    if a == b {
        return true;
    }
    let resolve = |p: &std::path::Path| -> Option<PathBuf> {
        if let Ok(canon) = std::fs::canonicalize(p) {
            return Some(canon);
        }
        let parent = p.parent().filter(|parent| !parent.as_os_str().is_empty());
        let parent = match parent {
            Some(dir) => std::fs::canonicalize(dir).ok()?,
            None => std::env::current_dir().ok()?,
        };
        Some(parent.join(p.file_name()?))
    };
    matches!((resolve(a), resolve(b)), (Some(pa), Some(pb)) if pa == pb)
}

fn run_init(args: &InitArgs) -> Result<()> {
    let workspace = Workspace::new(&args.dir);
    let keys = KeySet {
        root: args.root.resolve()?,
        targets: KeyPair::generate()?,
        snapshot: KeyPair::generate()?,
        timestamp: KeyPair::generate()?,
    };
    let report = init(&workspace, &keys, Timestamp::now(), args.force)?;

    println!("channel:  {}", workspace.channel().path().display());
    for path in &report.metadata {
        println!("  wrote   {}", path.display());
    }
    println!(
        "root:     {} of {} key(s)",
        report.root_threshold,
        report.root_key_ids.len()
    );
    for key_id in &report.root_key_ids {
        println!("  key id  {key_id}");
    }
    println!(
        "keys:     {} — do not publish; the root key belongs in offline storage",
        workspace.keys().path().display()
    );
    #[cfg(not(unix))]
    println!(
        "warning:  this platform has no owner-only enforcement; restrict that directory yourself"
    );

    if let Some((host, channel)) = args.host.resolve()? {
        let mut pushed = Vec::new();
        let outcome = remote::push_metadata(&host, channel, &report.metadata, &mut pushed);
        report_push(host.repo(), channel, &pushed, &outcome);
        outcome?;
    }
    Ok(())
}

fn run_verify(args: &VerifyArgs) -> Result<()> {
    let root = read(&args.root)?;
    let generation = verify::verify(&args.base_url, &root, Timestamp::now())?;

    println!("channel:  {}", args.base_url);
    println!("root:     {}", args.root.display());
    let Some(generation) = generation else {
        println!("release:  none");
        return Ok(());
    };
    println!(
        "release:  v{} published {} (revision {})",
        generation.version, generation.published, generation.source_revision
    );
    println!("artifacts: {}", generation.artifacts);
    println!("generation: {}", generation.generation_id);
    Ok(())
}

fn run_check(args: &CheckArgs) -> Result<()> {
    let workspace = Workspace::new(&args.dir);
    let chain = check(&workspace, Timestamp::now())?;

    println!("channel:  {}", workspace.channel().path().display());
    println!(
        "root:     {} of {} key(s), {} signature(s)",
        chain.root_threshold,
        chain.root_key_ids.len(),
        chain.root_signatures
    );
    for key_id in &chain.root_key_ids {
        println!("  key id  {key_id}");
    }
    report_expiries(&chain.roles);
    println!("verified: the chain refreshes against its own root");
    Ok(())
}

/// Report when each online role lapses. A re-sign's whole purpose is to move
/// these, so a scheduled run's log has to show where they landed.
fn report_expiries(roles: &[SignedRole]) {
    for role in roles {
        println!(
            "{:<10} v{} expires {}",
            role.role, role.version, role.expires
        );
    }
}

/// Report what reached the host, including on the runs that ended early — a
/// partial publish is exactly when the operator needs to see how far it got.
fn report_push(repo: &Repo, channel: &str, pushed: &[String], outcome: &Result<()>) {
    let verdict = match outcome {
        Ok(()) => "published",
        Err(retrovert_publish::Error::PublishStopped { .. }) => "stopped short",
        Err(_) => "failed",
    };
    println!("host:     {repo} ({verdict})");
    for asset in pushed {
        println!("  pushed  {asset}");
    }
    println!("base url: {}", remote::base_url(repo, channel));
}

fn read(path: &PathBuf) -> Result<Vec<u8>> {
    std::fs::read(path).map_err(|e| retrovert_publish::Error::Io {
        path: path.clone(),
        source: e,
    })
}
