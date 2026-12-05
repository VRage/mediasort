//! `mediasort serve`: runs the web UI.

use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Args;

#[derive(Args, Debug)]
pub struct ServeArgs {
    /// Address to listen on (default: web.listen from the settings, 127.0.0.1:8080).
    /// Use 0.0.0.0:8080 to reach the UI from other devices (set a password!)
    #[arg(long)]
    pub listen: Option<SocketAddr>,

    /// Start the watcher right away (folders from the settings)
    #[arg(long)]
    pub watch: bool,
}

pub fn run(args: &ServeArgs, config_path: PathBuf, out: &mut dyn Write) -> Result<()> {
    let settings = mediasort_infra::settings::load(&config_path)?;
    let listen: SocketAddr = match args.listen {
        Some(addr) => addr,
        None => settings
            .web
            .listen
            .parse()
            .with_context(|| format!("invalid web.listen '{}'", settings.web.listen))?,
    };
    let shown = if listen.ip().is_unspecified() {
        format!(
            "http://localhost:{} (and this machine's network address)",
            listen.port()
        )
    } else {
        format!("http://{listen}")
    };
    writeln!(out, "mediasort web UI: {shown}  –  press Ctrl+C to stop.")?;
    if !listen.ip().is_loopback() && settings.web.password.is_empty() {
        writeln!(
            out,
            "  ! Reachable from the network without a password. Set one: mediasort config set web.password <PASSWORD>"
        )?;
    }
    out.flush()?;
    tokio::runtime::Runtime::new()
        .context("cannot start the async runtime")?
        .block_on(mediasort_web::serve(listen, config_path, args.watch))
        .with_context(|| format!("cannot listen on {listen}"))
}

#[cfg(test)]
mod tests {
    use crate::commands::{Cli, run};
    use clap::Parser;
    use std::net::TcpListener;

    #[test]
    fn serve_fails_on_a_busy_port() {
        let busy = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = busy.local_addr().unwrap().to_string();
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("c.toml");
        let cli = Cli::try_parse_from([
            "mediasort",
            "--config",
            config.to_str().unwrap(),
            "serve",
            "--listen",
            &addr,
        ])
        .unwrap();
        let mut out = Vec::new();
        let err = run(cli, &mut out).unwrap_err();
        assert!(format!("{err:#}").contains("cannot listen"), "{err:#}");
        assert!(
            String::from_utf8(out)
                .unwrap()
                .starts_with("mediasort web UI: http://127.0.0.1:")
        );
    }

    #[test]
    fn listen_default_is_localhost() {
        let cli = Cli::try_parse_from(["mediasort", "serve"]).unwrap();
        match cli.command {
            crate::commands::Command::Serve(a) => {
                assert!(a.listen.is_none(), "taken from web.listen");
                assert!(!a.watch);
            }
            _ => unreachable!(),
        }
    }
}
