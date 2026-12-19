use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};

use search_gateway::agents::Window;
use search_gateway::config::Config;
use search_gateway::gateway::Gateway;
use search_gateway::server;
use search_gateway::store::Store;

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
    Stdio {
        /// Kunci agen (sgw_...). Bisa juga lewat SEARCH_GATEWAY_AGENT_KEY.
        #[arg(long, env = "SEARCH_GATEWAY_AGENT_KEY", hide_env_values = true)]
        agent_key: String,
    },
    /// Tampilkan saldo dan status tiap kunci TinyFish.
    Status,
    /// Kelola kunci agen.
    #[command(subcommand)]
    Key(KeyCmd),
    /// Kelola limit request agen.
    #[command(subcommand)]
    Limit(LimitCmd),
    /// Tampilkan log panggilan terakhir.
    Log {
        #[arg(long)]
        agent: Option<String>,
        #[arg(short = 'n', long, default_value_t = 30)]
        jumlah: i64,
    },
}

#[derive(Subcommand)]
enum KeyCmd {
    /// Buat kunci untuk agen baru. Kunci hanya tampil sekali.
    Create {
        name: String,
        /// Tool yang boleh dipakai, dipisah koma: nama tool, group:<layanan>, atau *.
        #[arg(long)]
        tools: Option<String>,
    },
    /// Daftar agen dan izinnya.
    List,
    /// Cabut kunci agen.
    Revoke { name: String },
    /// Buat kunci baru untuk agen yang sudah ada (kunci lama tidak berlaku lagi).
    Rotate { name: String },
    /// Ubah izin tool agen. Pakai * untuk semua tool.
    Tools { name: String, tools: String },
}

#[derive(Subcommand)]
enum LimitCmd {
    /// Pasang limit request. Contoh: limit set clite --per hari --max 500 --tool search
    Set {
        agent: String,
        /// Jendela waktu bergulir: menit, jam, hari, bulan (30 hari).
        #[arg(long)]
        per: String,
        /// Jumlah request maksimal di jendela itu.
        #[arg(long)]
        max: i64,
        /// Nama tool, group:<layanan>, atau * untuk semua tool.
        #[arg(long, default_value = "*")]
        tool: String,
    },
    /// Hapus limit request.
    Rm {
        agent: String,
        #[arg(long)]
        per: String,
        #[arg(long, default_value = "*")]
        tool: String,
    },
    /// Daftar limit.
    List { agent: Option<String> },
}

fn parse_tools(s: &str) -> Option<Vec<String>> {
    let items: Vec<String> = s.split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
    if items.is_empty() || items.iter().any(|t| t == "*") {
        None
    } else {
        Some(items)
    }
}

fn fmt_time(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|d| d.with_timezone(&chrono::FixedOffset::east_opt(7 * 3600).expect("offset")).format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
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
    let store = Arc::new(Store::open(Path::new(&cfg.storage.path))?);

    // Perintah admin tidak butuh kunci TinyFish.
    match &cli.cmd {
        Cmd::Key(cmd) => return key_cmd(&store, cmd),
        Cmd::Limit(cmd) => return limit_cmd(&store, cmd),
        Cmd::Log { agent, jumlah } => {
            for c in store.recent_calls(agent.as_deref(), *jumlah)? {
                println!(
                    "{}  {:<10} {:<26} {:<10} {:<8} {:>6}ms  {}",
                    fmt_time(c.ts),
                    c.agent,
                    c.tool,
                    c.upstream_key.unwrap_or_else(|| "-".into()),
                    c.status,
                    c.duration_ms.unwrap_or(0),
                    c.note.unwrap_or_default()
                );
            }
            return Ok(());
        }
        _ => {}
    }

    let keys = cfg.resolve_keys()?;
    let gw = Arc::new(Gateway::new(cfg, keys, store));
    match cli.cmd {
        Cmd::Serve { listen } => {
            let listen = listen.unwrap_or_else(|| gw.cfg.server.listen.clone());
            gw.spawn_balance_loop();
            server::serve_http(gw, &listen).await
        }
        Cmd::Stdio { agent_key } => {
            let caller = search_gateway::access::authenticate(&gw, Some(&agent_key))
                .context("kunci agen tidak valid atau sudah dicabut")?;
            gw.spawn_balance_loop();
            server::serve_stdio(gw, caller).await
        }
        Cmd::Status => {
            gw.refresh_balances().await;
            for s in gw.pool.status() {
                let saldo = s.balance_usd.map(|b| format!("${b:.2}")).unwrap_or_else(|| "tidak terbaca".into());
                println!("{:<12} saldo {saldo}", s.name);
            }
            Ok(())
        }
        Cmd::Key(_) | Cmd::Limit(_) | Cmd::Log { .. } => unreachable!(),
    }
}

fn key_cmd(store: &Store, cmd: &KeyCmd) -> Result<()> {
    match cmd {
        KeyCmd::Create { name, tools } => {
            let key = store.create_agent(name, tools.as_deref().and_then(parse_tools))?;
            println!("Kunci untuk agen {name} (simpan sekarang, tidak bisa ditampilkan lagi):\n{key}");
        }
        KeyCmd::List => {
            for a in store.list_agents()? {
                let tools = a.allowed_tools.map(|t| t.join(",")).unwrap_or_else(|| "*".into());
                let state = if a.revoked_at.is_some() { "dicabut" } else { "aktif" };
                println!("{:<12} {}…  {:<8} tool: {tools}", a.name, a.prefix, state);
            }
        }
        KeyCmd::Revoke { name } => {
            store.revoke_agent(name)?;
            println!("Kunci agen {name} dicabut.");
        }
        KeyCmd::Rotate { name } => {
            let key = store.rotate_agent(name)?;
            println!("Kunci baru untuk agen {name} (kunci lama tidak berlaku lagi):\n{key}");
        }
        KeyCmd::Tools { name, tools } => {
            store.set_agent_tools(name, parse_tools(tools))?;
            println!("Izin tool agen {name} diperbarui.");
        }
    }
    Ok(())
}

fn limit_cmd(store: &Store, cmd: &LimitCmd) -> Result<()> {
    match cmd {
        LimitCmd::Set { agent, per, max, tool } => {
            if *max < 0 {
                bail!("--max tidak boleh negatif");
            }
            store.set_request_limit(agent, tool, Window::parse(per)?, Some(*max))?;
            println!("Limit {agent}: {max} request per {per} untuk {tool}.");
        }
        LimitCmd::Rm { agent, per, tool } => {
            store.set_request_limit(agent, tool, Window::parse(per)?, None)?;
            println!("Limit {agent} per {per} untuk {tool} dihapus.");
        }
        LimitCmd::List { agent } => {
            for l in store.list_limits(agent.as_deref())? {
                let max = l.max_requests.map(|m| m.to_string()).unwrap_or_else(|| "-".into());
                println!("{:<12} {:<24} per {:<6} {max} request", l.agent, l.scope, l.window.as_str());
            }
        }
    }
    Ok(())
}
