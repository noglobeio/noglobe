//! `noglobe` — operator CLI.
//!
//! Milestone 1 commands operate on local disks only. Remote administration
//! via the admin API is planned (see docs/implementation/roadmap.md).

mod certs;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use clap::{Parser, Subcommand};
use noglobe_core::id::ClusterId;
use noglobe_disk::{FormatOptions, SlotStatus};

#[derive(Debug, Parser)]
#[command(
    name = "noglobe",
    version,
    about = "Noglobe object storage operator CLI"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Print version information.
    Version,
    /// Local disk management.
    #[command(subcommand)]
    Disk(DiskCommand),
    /// Server administration.
    #[command(subcommand)]
    Admin(AdminCommand),
    /// Cluster setup.
    #[command(subcommand)]
    Cluster(ClusterCommand),
}

#[derive(Debug, Subcommand)]
enum ClusterCommand {
    /// Create the certificates nodes identify themselves with.
    ///
    /// Writes ca.crt, ca.key and node-N.crt / node-N.key into DIR. Copy
    /// ca.crt and one node's own pair to that node. Keep ca.key offline: who
    /// has it can add nodes. Existing files are never replaced, so running
    /// the command again with a new number adds a node.
    Certs {
        dir: PathBuf,
        /// Node numbers, e.g. 1,2,3.
        #[arg(long, value_delimiter = ',', required = true)]
        nodes: Vec<u64>,
        /// Validity in days.
        #[arg(long, default_value_t = 3650)]
        days: u32,
    },
}

#[derive(Debug, Subcommand)]
enum AdminCommand {
    /// Create the first (root) user, the built-in policies and, if missing,
    /// the master key file. There are no default credentials: this is the
    /// only way to create the first user.
    ///
    /// Run it once, with the server STOPPED (it takes the exclusive disk
    /// locks). The password comes from stdin (--password-stdin) or is
    /// generated and printed once (--generate-password).
    Bootstrap {
        /// Server configuration file (the same one noglobed uses).
        #[arg(long, env = "NOGLOBE_CONFIG")]
        config: PathBuf,
        /// Name of the root user.
        #[arg(long, default_value = "root")]
        user: String,
        /// Read the root password from the first line of stdin.
        #[arg(
            long,
            conflicts_with = "generate_password",
            required_unless_present = "generate_password"
        )]
        password_stdin: bool,
        /// Generate a strong random password and print it once.
        #[arg(long)]
        generate_password: bool,
    },
    /// Exit 0 if a running server is ready for requests (for health checks).
    Ready {
        /// The server's admin listener.
        #[arg(long, default_value = "127.0.0.1:9001")]
        admin: String,
    },
}

#[derive(Debug, Subcommand)]
enum DiskCommand {
    /// Format an EMPTY directory as a Noglobe disk.
    ///
    /// Refuses non-empty directories and already-formatted disks. The path
    /// must be repeated with --confirm. This is the only command that writes
    /// a superblock; the server never formats disks.
    Format {
        /// Directory (normally a dedicated mount point) to format.
        path: PathBuf,
        /// Repeat the disk path to confirm.
        #[arg(long, value_name = "PATH")]
        confirm: PathBuf,
        /// Cluster (deployment) id to bind the disk to. Omit for the first
        /// disk of a new deployment; pass the printed id for every further
        /// disk of the same deployment.
        #[arg(long)]
        cluster_id: Option<ClusterId>,
    },
    /// Verify every chunk on a disk (block CRCs and BLAKE3 digests).
    ///
    /// Takes the disk lock, so the server must not be running on this disk.
    /// Read-only unless --quarantine is given, which moves corrupt chunks to
    /// quarantine/corrupt/ (never deletes). Exit code 4 if corruption is found.
    Verify {
        path: PathBuf,
        /// Move corrupt chunks into quarantine/corrupt/.
        #[arg(long)]
        quarantine: bool,
    },
    /// Show both superblock copies of a disk. Read-only; safe on a disk in use.
    Inspect {
        path: PathBuf,
        /// Emit JSON instead of text.
        #[arg(long)]
        json: bool,
    },
}

fn main() -> ExitCode {
    noglobe_server::startup::keep_files_private();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("NOGLOBE_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .init();
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("noglobe: error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    match cli.command {
        Command::Version => {
            println!("noglobe {}", noglobe_core::VERSION);
            Ok(ExitCode::SUCCESS)
        }
        Command::Disk(DiskCommand::Format {
            path,
            confirm,
            cluster_id,
        }) => {
            let new_cluster = cluster_id.is_none();
            let cluster_id = cluster_id.unwrap_or_else(ClusterId::generate);
            let sb = noglobe_disk::format(
                &path,
                &FormatOptions {
                    cluster_id,
                    confirm_path: confirm,
                },
            )
            .with_context(|| format!("formatting {}", path.display()))?;
            println!("formatted {}", path.display());
            println!("  disk_id:    {}", sb.disk_id);
            println!("  cluster_id: {}", sb.cluster_id);
            if new_cluster {
                println!(
                    "  (new cluster id generated; pass --cluster-id {} when formatting further disks of this deployment)",
                    sb.cluster_id
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Cluster(ClusterCommand::Certs { dir, nodes, days }) => {
            certs::create(&dir, &nodes, days)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Disk(DiskCommand::Verify { path, quarantine }) => verify(&path, quarantine),
        Command::Admin(AdminCommand::Bootstrap {
            config,
            user,
            password_stdin,
            generate_password: _,
        }) => bootstrap(&config, &user, password_stdin),
        Command::Admin(AdminCommand::Ready { admin }) => ready(&admin),
        Command::Disk(DiskCommand::Inspect { path, json }) => {
            let report = noglobe_disk::inspect(&path)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!("disk {}", report.path.display());
                for (name, slot) in [("primary", &report.primary), ("backup", &report.backup)] {
                    match slot {
                        SlotStatus::Valid { superblock: sb } => println!(
                            "  {name:8} valid   disk_id={} cluster_id={} format_version={} created_by={:?}",
                            sb.disk_id, sb.cluster_id, sb.format_version, sb.created_by
                        ),
                        SlotStatus::Missing => println!("  {name:8} missing"),
                        SlotStatus::Corrupt { reason } => println!("  {name:8} CORRUPT ({reason})"),
                    }
                }
            }
            let healthy = matches!(report.primary, SlotStatus::Valid { .. })
                && matches!(report.backup, SlotStatus::Valid { .. });
            Ok(if healthy {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(3)
            })
        }
    }
}

fn ready(admin: &str) -> anyhow::Result<ExitCode> {
    use std::io::{Read, Write};
    use std::net::ToSocketAddrs;
    let limit = std::time::Duration::from_secs(3);
    let addr = admin
        .to_socket_addrs()?
        .next()
        .with_context(|| format!("no address for {admin}"))?;
    let mut c = std::net::TcpStream::connect_timeout(&addr, limit)?;
    c.set_read_timeout(Some(limit))?;
    c.write_all(b"GET /health/ready HTTP/1.0\r\n\r\n")?;
    let mut status = [0; 12];
    c.read_exact(&mut status)?;
    let ok = status.ends_with(b" 200");
    println!("{}", if ok { "ready" } else { "not ready" });
    Ok(if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn verify(path: &std::path::Path, quarantine: bool) -> anyhow::Result<ExitCode> {
    let disk = noglobe_disk::open(path).with_context(|| format!("opening {}", path.display()))?;
    let store = noglobe_chunk::ChunkStore::new(disk)?;
    let ids = store.list()?;
    let (mut ok, mut corrupt, mut bytes) = (0u64, 0u64, 0u64);
    for id in ids {
        let result = store
            .open(id)
            .and_then(|mut r| r.verify().map(|()| r.len()));
        match result {
            Ok(len) => {
                ok += 1;
                bytes += len;
            }
            Err(e) if e.is_corruption() => {
                corrupt += 1;
                println!("CORRUPT {id}: {e}");
                if quarantine {
                    let to = store.quarantine(id, &e.to_string())?;
                    println!("  quarantined to {}", to.display());
                }
            }
            Err(e) => return Err(e).with_context(|| format!("reading chunk {id}")),
        }
    }
    println!("verified {ok} chunk(s), {bytes} bytes OK; {corrupt} corrupt");
    Ok(if corrupt == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(4)
    })
}

fn bootstrap(
    config_path: &std::path::Path,
    user: &str,
    password_stdin: bool,
) -> anyhow::Result<ExitCode> {
    use noglobe_server::identity::{self, RootPassword};
    let config = noglobe_server::Config::load(config_path)?;
    let pw = if password_stdin {
        let mut line = String::new();
        std::io::stdin()
            .read_line(&mut line)
            .context("reading password from stdin")?;
        let p = line.trim_end_matches(['\r', '\n']).to_string();
        RootPassword::Given(p)
    } else {
        RootPassword::Generate
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let report = rt.block_on(identity::bootstrap(&config, user, pw))?;
    println!(
        "IAM bootstrapped: root user {:?} created with built-in policies.",
        report.user
    );
    if report.master_key_created {
        println!(
            "Master key created: {} (mode 0600). Back it up securely: without it,",
            report.master_key_file.display()
        );
        println!("access keys and MFA secrets cannot be decrypted.");
    } else {
        println!(
            "Using existing master key: {}",
            report.master_key_file.display()
        );
    }
    if let Some(p) = report.generated_password {
        println!();
        println!("Generated root password (shown only once):");
        println!("  {p}");
    }
    println!();
    println!(
        "Next: start noglobed and sign in to the console; MFA enrollment is required on first login."
    );
    Ok(ExitCode::SUCCESS)
}
