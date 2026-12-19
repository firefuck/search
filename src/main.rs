use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use clap::{Parser, Subcommand};

use search_gateway::config::Config;
use search_gateway::gateway::Gateway;
use search_gateway::rpc::Caller;
use search_gateway::store::Store;
use search_gateway::server;

#[derive(Parser)]
#[command(name = "search-gateway", version, about = "Gateway MCP untuk layanan TinyFish")]
struct Cli {
    /// File config TOML.
    #[arg(short, long, global = true, default_value = "gateway.toml", env = "SEARCH_GATEWAY_CONFIG")]
    config: PathBuf,
    /// File .env berisi kunci TinyFish. Diabaikan kalau tidak ada.
    #[arg(long, global = true, default_value = ".env")]
    env_file: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Jalankan server MCP HTTP untuk banyak agen.
    Serve {
        /// Alamat dengar, menimpa `server.listen` di config.
        #[arg(long)]
        listen: Option<String>,
    },
    /// Jalankan server MCP lewat stdin/stdout, untuk satu agen di mesin yang sama.
    Stdio,
    /// Tampilkan saldo dan status tiap kunci TinyFish.
    Status,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    // Log selalu ke stderr, karena stdout dipakai protokol pada mode stdio.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("SEARCH_GATEWAY_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    if cli.env_file.exists() {
        dotenvy::from_path(&cli.env_file)?;
    }
    let cfg = Config::load(&cli.config)?;
    let keys = cfg.resolve_keys()?;
    let store = Arc::new(Store::open(std::path::Path::new(&cfg.storage.path))?);
    let gw = Arc::new(Gateway::new(cfg, keys, store));

    match cli.cmd {
        Cmd::Serve { listen } => {
            let listen = listen.unwrap_or_else(|| gw.cfg.server.listen.clone());
            gw.spawn_balance_loop();
            server::serve_http(gw, &listen).await
        }
        Cmd::Stdio => {
            gw.spawn_balance_loop();
            server::serve_stdio(gw, Caller { agent: Some("stdio".into()) }).await
        }
        Cmd::Status => {
            gw.refresh_balances().await;
            for s in gw.pool.status() {
                let saldo = s.balance_usd.map(|b| format!("${b:.2}")).unwrap_or_else(|| "tidak terbaca".into());
                println!("{:<12} saldo {saldo}", s.name);
            }
            Ok(())
        }
    }
}
