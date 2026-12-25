//! `noglobed` — the Noglobe server daemon.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use noglobe_server::config::{Config, LogFormat};
use noglobe_server::{Server, startup};
use tracing_subscriber::EnvFilter;

/// Faster with many threads than the allocator of the C library.
#[cfg(feature = "mimalloc")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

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
}

fn main() -> ExitCode {
    let args = Args::parse();
    startup::keep_files_private();
    let config = match Config::load(&args.config) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("noglobed: {e}");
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
    match runtime.block_on(async {
        let server = Server::bind(config).await?;
        server.serve(shutdown_signal()).await
    }) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!("fatal: {e:#}");
            eprintln!("noglobed: {e:#}");
            ExitCode::FAILURE
        }
    }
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
