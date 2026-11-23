use std::net::{Ipv6Addr, SocketAddr, SocketAddrV6};
use std::path::PathBuf;

use clap::Parser;
use color_eyre::{
    config::Theme,
    eyre::{self, Context},
};
use serde::Deserialize;
use tokio::net::TcpListener;
use tokio::signal;
use tower::ServiceBuilder;
use tower_http::{
    catch_panic::CatchPanicLayer,
    compression::CompressionLayer,
    trace::{DefaultMakeSpan, TraceLayer},
};
use tracing::Level;
use tracing_error::ErrorLayer;

mod cli_level_filter;
mod error;
mod routes;
mod youtube;

use cli_level_filter::CliLevelFilter;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

#[inline]
const fn default_listen_addr() -> SocketAddr {
    SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, 3000, 0, 0))
}

fn default_models_dir() -> PathBuf {
    PathBuf::from("tools/checkpoints")
}

#[derive(Parser, Deserialize)]
#[command(version, about, long_about = None)]
#[command(propagate_version = true)]
struct Cli {
    #[clap(short, long, env = "RUST_LOG")]
    #[serde(default)]
    log_level: CliLevelFilter,
    #[clap(short, long, env = "LISTEN_ADDR")]
    #[serde(default = "default_listen_addr")]
    addr: SocketAddr,
    /// Directory containing the processing pipeline's ONNX models.
    #[clap(long, env = "OSCILI_MODELS_DIR")]
    #[serde(default = "default_models_dir")]
    models_dir: PathBuf,
}

impl Default for Cli {
    fn default() -> Self {
        Self {
            log_level: CliLevelFilter::default(),
            addr: default_listen_addr(),
            models_dir: default_models_dir(),
        }
    }
}

#[derive(Clone)]
struct ApiState {
    models_dir: PathBuf,
}

#[tokio::main]
async fn main() -> eyre::Result<()> {
    dotenvy::dotenv().ok();
    let color = supports_color::on(supports_color::Stream::Stderr)
        .map(|c| c.has_basic)
        .unwrap_or_default();

    color_eyre::config::HookBuilder::default()
        .theme(if color {
            Theme::dark()
        } else {
            Theme::default()
        })
        .display_env_section(false)
        .install()?;

    let mut config: Cli = match std::fs::read_to_string("config.toml") {
        Ok(file) => toml::from_str(&file).wrap_err("Failed to deserialize config file")?,
        Err(e) => {
            eprintln!("Failed to open config file: {}", e);
            eprintln!("Using default config");
            Cli::default()
        }
    };
    config.update_from(std::env::args_os());

    tracing_subscriber::registry()
        .with(ErrorLayer::default())
        .with(config.log_level.0)
        .with(tracing_subscriber::fmt::layer().with_ansi(color))
        .init();

    let app = routes::router()
        .layer(
            ServiceBuilder::new()
                .layer(CatchPanicLayer::custom(error::PanicHandler))
                .layer(CompressionLayer::new().br(true).gzip(true))
                .layer(
                    TraceLayer::new_for_http()
                        .make_span_with(DefaultMakeSpan::new().level(Level::INFO)),
                ),
        )
        .with_state(ApiState {
            models_dir: config.models_dir,
        });

    let listener = TcpListener::bind(config.addr)
        .await
        .wrap_err_with(|| format!("Failed to open listener on {}", config.addr))?;
    tracing::info!("Listening on {}", config.addr);

    axum::serve(listener, app.into_make_service())
        .with_graceful_shutdown(shutdown_signal())
        .await
        .wrap_err("Failed to serve make service")
}

pub async fn shutdown_signal() {
    let ctrl_c = async {
        signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("failed to install signal handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
