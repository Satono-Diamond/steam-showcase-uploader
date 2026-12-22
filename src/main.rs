mod browser;
mod cdp;
mod image_patch;
mod server;
mod uploader;

use anyhow::Result;
use clap::Parser;
use std::net::SocketAddr;
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;

#[derive(Parser, Debug)]
#[command(
    name = "steam-showcase-uploader",
    version,
    about = "Open-source Rust tool for uploading long-image Steam profile showcases"
)]
struct Args {
    /// Local port for the Web UI (0 = auto pick a free port)
    #[arg(short, long, default_value_t = 0)]
    port: u16,

    /// Optional explicit path to Chrome / Edge executable
    #[arg(short, long)]
    browser: Option<PathBuf>,

    /// Do not automatically open the Web UI in your default browser
    #[arg(long, default_value_t = false)]
    no_open: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let data_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("data")))
        .unwrap_or_else(|| PathBuf::from("data"));
    std::fs::create_dir_all(&data_dir)?;

    let state = server::AppState::new(args.browser, data_dir);
    let app = server::build_router(state);

    let bind_addr = SocketAddr::from(([127, 0, 0, 1], args.port));
    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;
    let url = format!("http://{}", local_addr);

    println!("====================================================");
    println!("  Steam 展柜一键上传工具 (Rust 开源版)");
    println!("  本地控制台地址: {}", url);
    println!("  按 Ctrl+C 退出程序");
    println!("====================================================");

    if !args.no_open {
        let _ = open::that(&url);
    }

    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            println!("\n正在退出并清理会话...");
        })
        .await?;

    Ok(())
}
