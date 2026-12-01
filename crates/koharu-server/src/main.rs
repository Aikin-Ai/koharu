use clap::Parser;

#[derive(Parser)]
#[command(
    name = "koharu-server",
    about = "Koharu's headless HTTP API server for browser extensions"
)]
struct Args {
    /// Address to bind the HTTP API to.
    #[arg(long, default_value = "127.0.0.1")]
    host: String,

    /// Port to bind the HTTP API to.
    #[arg(long, default_value_t = 7890)]
    port: u16,

    /// Directory holding `*.khr` projects (defaults to the desktop app's
    /// `projects` folder).
    #[arg(long)]
    projects: Option<std::path::PathBuf>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "koharu_server=info,koharu=info".into()),
        )
        .init();
    let args = Args::parse();
    koharu_server::serve(koharu_server::Options {
        host: args.host,
        port: args.port,
        projects: args.projects,
    })
    .await
}
