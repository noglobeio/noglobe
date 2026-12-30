//! `noglobed` — the Noglobe server daemon.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use noglobe_server::config::{Config, LogFormat};
use noglobe_server::{Server, startup, trial};
use tracing_subscriber::EnvFilter;

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

#[derive(Debug, Parser)]
#[command(name = "noglobed", version, about = "Noglobe object storage server")]
struct Args {
    /// Path to the TOML configuration file.
    #[arg(
        short,
        long,
        env = "NOGLOBE_CONFIG",
        default_value = "/etc/noglobe/noglobe.toml"
    )]
    config: PathBuf,
    /// Validate the configuration and open every disk (briefly taking its lock), then exit.
    #[arg(long)]
    check_config: bool,
    /// Look around without setting anything up. Everything is kept in a new
    /// temporary directory and deleted when the server stops. The configuration
    /// file is not read.
    #[arg(long = "try", conflicts_with = "check_config")]
    trial: bool,
    /// Address for the S3 API and the console with --try.
    #[arg(
        long,
        value_name = "ADDRESS",
        env = "NOGLOBE_TRY_LISTEN",
        default_value = "127.0.0.1:9000"
    )]
    try_listen: SocketAddr,
}

fn main() -> ExitCode {
    let args = Args::parse();
    startup::keep_files_private();
    if args.trial {
        return try_out(args.try_listen);
    }
    let config = match Config::load(&args.config) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("noglobed: {e}");
            if e.is_missing() {
                eprintln!(
                    "Run \"noglobe setup\" first: https://noglobe.io/docs/quick-start.html"
                );
            }
            return ExitCode::from(2);
        }
    };
    init_tracing(config.log.format);

    if args.check_config {
        return match startup::open_disks(&config) {
            Ok(disks) => {
                println!("configuration OK: {} disk(s) opened", disks.len());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("noglobed: {e:#}");
                ExitCode::from(2)
            }
        };
    }

    run(async {
        let server = Server::bind(config).await?;
        server.serve(shutdown_signal()).await
    })
}

fn run(server: impl Future<Output = anyhow::Result<()>>) -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("noglobed: failed to start runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(server) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!("fatal: {e:#}");
            eprintln!("noglobed: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn try_out(listen: SocketAddr) -> ExitCode {
    // What a visitor needs is on the screen, not between log lines.
    let filter = EnvFilter::try_from_env("NOGLOBE_LOG").unwrap_or_else(|_| EnvFilter::new("error"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
    run(async move {
        // From the beginning, so that nothing is left if it is stopped early.
        let mut stop = Box::pin(shutdown_signal());
        let parent = std::env::temp_dir();
        let trial = tokio::select! {
            biased;
            () = &mut stop => return Ok(()),
            t = trial::start(&parent, listen) => t?,
        };
        let port = trial.server.s3_addr()?.port();
        println!(
            "\n  noglobe {} is running, to try it out.\n\n  \
             Open      http://localhost:{port}\n  \
             User      root\n  \
             Password  {}\n\n  \
             Everything you store is deleted when it stops (Ctrl+C).\n  \
             To keep data: https://noglobe.io/docs/quick-start.html\n",
            noglobe_core::VERSION,
            trial.password,
        );
        let trial::Trial {
            server, directory, ..
        } = trial;
        let served = server.serve(stop).await;
        drop(directory);
        served
    })
}

fn init_tracing(format: LogFormat) {
    let filter = EnvFilter::try_from_env("NOGLOBE_LOG")
        .unwrap_or_else(|_| EnvFilter::new("info,openraft=warn"));
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true);
    match format {
        LogFormat::Text => builder.init(),
        LogFormat::Json => builder.json().init(),
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = term => {},
    }
}
