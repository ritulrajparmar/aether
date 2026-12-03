use aetherd::agent::{self, AgentSpec, Manager};
use aetherd::clients::ClientStore;
use aetherd::config::Config;
use aetherd::gateway::{self, AppInner, Upstream};
use aetherd::paths::{Paths, write_private};
use aetherd::recorder::Recorder;
use aetherd::scheduler::Scheduler;
use aetherd::{auth, supervisor};
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::sync::Arc;

#[derive(Parser)]
#[command(name = "aetherd", version, about = "Aether local-AI control plane daemon")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the daemon (default).
    Run,
    /// Print the gateway URL and the path of the admin token file.
    Token,
    /// Print the exact llama-server command line aetherd would run.
    PrintArgs,
    /// Print the effective configuration as TOML.
    PrintConfig,
    /// Print the models.ini that `[[models]]` in config.toml generates.
    PrintPresets,
    /// Run aetherd as a per-user service: a LaunchAgent (macOS) or a systemd user unit (Linux).
    /// Restarts after a crash, not after a clean stop. Reinstalling replaces and restarts it.
    InstallAgent {
        /// Write the file but don't load or start it.
        #[arg(long)]
        no_load: bool,
        /// Print the service definition and exit.
        #[arg(long)]
        print: bool,
    },
    /// Stop the service and remove its definition.
    UninstallAgent {
        /// Remove the file without unloading (if it is already unloaded).
        #[arg(long)]
        no_unload: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    use std::io::IsTerminal;
    tracing_subscriber::fmt()
        .with_ansi(std::io::stdout().is_terminal())
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_env("AETHER_LOG").unwrap_or_else(|_| "info".into()))
        .init();
    let cli = Cli::parse();
    let paths = Paths::discover()?;
    paths.ensure()?;
    let cfg = Config::load(&paths.config)?;

    match cli.cmd.unwrap_or(Cmd::Run) {
        Cmd::Run => run(cfg, paths).await,
        Cmd::Token => {
            auth::load_or_create_token(&paths.token)?;
            println!("gateway: http://127.0.0.1:{}", cfg.gateway_port);
            println!("token file: {}", paths.token.display());
            Ok(())
        }
        Cmd::PrintArgs => {
            let engine = cfg.resolved_engine();
            let args = supervisor::build_args(&engine, 0, &paths.engine_key, "<engine-key>", &paths.default_preset);
            println!("{} {}", cfg.engine.binary.display(), args.join(" "));
            println!("(port 0 is replaced by a free loopback port at launch)");
            Ok(())
        }
        Cmd::PrintConfig => {
            print!("{}", toml::to_string_pretty(&cfg)?);
            Ok(())
        }
        Cmd::PrintPresets => {
            if cfg.models.is_empty() {
                println!("; no [[models]] in {}", paths.config.display());
            } else {
                print!("{}", aetherd::presets::render(&cfg.models)?);
            }
            Ok(())
        }
        Cmd::InstallAgent { no_load, print } => install_agent(&cfg, no_load, print),
        Cmd::UninstallAgent { no_unload } => {
            let (spec, file) = agent_spec(&cfg)?;
            let m = if no_unload {
                Manager::FileOnly
            } else {
                Manager::native()
            };
            if agent::uninstall(&m, &spec, &file)? {
                println!("removed {}", file.display());
            } else {
                println!("not installed ({})", file.display());
            }
            Ok(())
        }
    }
}

fn agent_spec(cfg: &Config) -> Result<(AgentSpec, std::path::PathBuf)> {
    let home = std::path::PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
    let exe = std::env::current_exe()
        .context("locate the aetherd binary")?
        .canonicalize()?;
    let spec = agent::default_spec(
        &home,
        exe,
        std::env::var_os("AETHER_HOME").map(Into::into),
        std::env::var("PATH").ok(),
        cfg.engine.stop_grace_secs,
    );
    let file = agent::agent_file(&home, std::env::var_os("XDG_CONFIG_HOME").map(Into::into), &spec);
    Ok((spec, file))
}

fn install_agent(cfg: &Config, no_load: bool, print: bool) -> Result<()> {
    let (spec, file) = agent_spec(cfg)?;
    let text = if cfg!(target_os = "macos") {
        agent::launchd_plist(&spec)
    } else {
        agent::systemd_unit(&spec)
    };
    if print {
        print!("{text}");
        return Ok(());
    }
    for w in agent::warnings(&spec, &cfg.engine.binary) {
        eprintln!("warning: {w}");
    }
    let m = if no_load { Manager::FileOnly } else { Manager::native() };
    agent::install(&m, &spec, &file, &text)?;
    println!("wrote {}", file.display());
    if no_load {
        println!("not loaded (--no-load)");
    } else if cfg!(target_os = "macos") {
        println!("loaded into launchd; daemon log: {}", spec.log_file.display());
    } else {
        println!(
            "enabled and started; logs: journalctl --user -u {}",
            agent::SYSTEMD_UNIT
        );
    }
    Ok(())
}

async fn run(cfg: Config, paths: Paths) -> Result<()> {
    let token = auth::load_or_create_token(&paths.token)?;
    if let Some(p) = aetherd::presets::write(&paths, &cfg.models)? {
        tracing::info!("wrote {} model presets to {}", cfg.models.len(), p.display());
    }
    let clients = ClientStore::open(&paths.clients_db)?;
    let recorder = if cfg.recorder.enabled {
        Recorder::start(paths.db.clone(), cfg.recorder.max_rows)?
    } else {
        Recorder::disabled(paths.db.clone())
    }
    .with_cache_window(std::time::Duration::from_secs(cfg.recorder.cache_window_secs));

    // Bind the gateway BEFORE starting the engine so a port clash fails fast.
    let addr = format!("127.0.0.1:{}", cfg.gateway_port);
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("bind {addr}"))?;

    let (upstream, sup) = match &cfg.upstream_override {
        Some(base) => (
            Upstream::Fixed {
                base_url: base.trim_end_matches('/').to_string(),
                key: cfg.upstream_override_key.clone(),
            },
            None,
        ),
        None => {
            let h = supervisor::spawn_with_logs(cfg.resolved_engine(), paths.clone(), cfg.engine_log.clone())?;
            (
                Upstream::Supervised {
                    state: h.state.clone(),
                    key: h.api_key.clone(),
                },
                Some(h),
            )
        }
    };

    let scheduler = Scheduler::new(cfg.scheduler.runtime());
    let state = Arc::new(AppInner {
        port: cfg.gateway_port,
        token,
        clients,
        scheduler: scheduler.clone(),
        upstream,
        http: gateway::http_client(),
        recorder,
        logs: sup.as_ref().map(|h| h.logs.clone()),
    });
    let state_json = serde_json::json!({
        "gateway": format!("http://127.0.0.1:{}", cfg.gateway_port),
        "pid": std::process::id(),
        "token_file": paths.token,
        "version": env!("CARGO_PKG_VERSION"),
    });
    write_private(&paths.state, serde_json::to_vec_pretty(&state_json)?.as_slice())?;
    tracing::info!("aether gateway listening on http://{addr}");

    axum::serve(listener, gateway::router(state))
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            // Refuse queued and new work so shutdown waits only for running requests.
            scheduler.close();
        })
        .await?;

    tracing::info!("shutting down");
    if let Some(h) = sup {
        h.shutdown().await;
    }
    let _ = std::fs::remove_file(&paths.state);
    Ok(())
}

async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
    let mut int = signal(SignalKind::interrupt()).expect("SIGINT handler");
    tokio::select! {
        _ = term.recv() => {},
        _ = int.recv() => {},
    }
}
