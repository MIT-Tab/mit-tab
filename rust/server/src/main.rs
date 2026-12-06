mod admin;
mod auth;
mod backups;
mod board;
mod cli;
mod config;
mod db;
mod domain;
mod email;
mod http;
mod integrations;
mod portals;
mod public;
mod registration;
mod render;
mod staff;

use std::process::ExitCode;

use crate::config::Config;
pub(crate) use crate::http::App;
pub(crate) use crate::http::support::{private, unavailable};

enum Command {
    Version,
    Serve,
    Migrate,
    Init,
    SimulateRounds,
    ExportStats(Vec<String>),
    LoadTest(Vec<String>),
}

impl Command {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self, &'static str> {
        let command = args.next().unwrap_or_else(|| "serve".into());
        match command.as_str() {
            "--version" | "-V" => Ok(Self::Version),
            "serve" => Ok(Self::Serve),
            "migrate" => Ok(Self::Migrate),
            "init" => Ok(Self::Init),
            "simulate-rounds" => Ok(Self::SimulateRounds),
            "export-stats" => Ok(Self::ExportStats(args.collect())),
            "load-test" => Ok(Self::LoadTest(args.collect())),
            _ => Err(
                "Usage: mittab-server [serve|migrate|init|simulate-rounds|export-stats|load-test]",
            ),
        }
    }
}

fn worker_threads() -> usize {
    if let Some(configured) = std::env::var("MITTAB_WORKER_THREADS")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|&count| count > 0)
    {
        return configured.min(64);
    }
    std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(2)
        .min(4)
}

fn main() -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads())
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("Could not start the MIT-Tab runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(async {
        match run().await {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => {
                eprintln!("{message}");
                ExitCode::FAILURE
            }
        }
    })
}

fn install_tls_provider() -> Result<(), &'static str> {
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .map_err(|_| "The TLS provider was already configured")
}

async fn run() -> Result<(), &'static str> {
    let command = Command::parse(std::env::args().skip(1))?;
    if matches!(command, Command::Version) {
        println!("mittab-server {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    install_tls_provider()?;
    let config = Config::from_env()?;
    let db = config.connect().await?;
    match command {
        Command::Version => unreachable!(),
        Command::ExportStats(args) => cli::maintenance::export_stats(&db, &args).await,
        Command::LoadTest(args) => cli::maintenance::load_test(&db, &args).await,
        Command::SimulateRounds => {
            let count = cli::tournament::simulate(&db).await?;
            eprintln!("Saved simulated results for {count} debates.");
            Ok(())
        }
        Command::Migrate | Command::Init => {
            db::schema::prepare(&db, matches!(command, Command::Init)).await?;
            eprintln!("MIT-Tab database is ready");
            Ok(())
        }
        Command::Serve => http::serve(config, db).await,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn outbound_tls_prefers_hybrid_key_exchange() {
        super::install_tls_provider().expect("install outbound TLS provider");
        let provider =
            rustls::crypto::CryptoProvider::get_default().expect("outbound TLS provider");
        assert_eq!(
            provider.kx_groups[0].name(),
            rustls::NamedGroup::X25519MLKEM768
        );
        assert!(
            provider
                .kx_groups
                .iter()
                .any(|group| group.name() == rustls::NamedGroup::X25519)
        );
        reqwest::Client::builder()
            .build()
            .expect("build HTTPS client");
    }
}
