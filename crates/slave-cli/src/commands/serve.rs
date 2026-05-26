//! `slave serve` — run the orchestrator as a JSON-RPC server over stdio.
//!
//! Used by the `/slave` slash commands that Claude Code / OpenCode ship: the
//! host invokes `slave serve --protocol stdio-jsonrpc`, then drives the
//! orchestrator by sending NDJSON `Event` frames on slave's stdin and reading
//! NDJSON `Directive` frames from slave's stdout.
//!
//! ## CRITICAL
//!
//! stdout is **reserved** for `Directive` frames. Anything written to stdout
//! that isn't a valid `Directive` will corrupt the host's parser. The CLI's
//! main() initialises tracing via `slave_telemetry::init`, which targets a
//! non-stdout sink, but we belt-and-brace by emitting our own status output
//! on **stderr only** inside this command.

use std::process::ExitCode;
use std::str::FromStr;

use rust_decimal::Decimal;
use slave_orchestrator::server::{self as orch_server, ServeOutcome};
use slave_persist::ProjectPaths;

use crate::config::{resolve_runtime_kind, Config};
use crate::error::CliError;

#[derive(Debug, Clone)]
pub struct Args {
    pub protocol: String,
    pub max_cost: Option<String>,
    pub runtime: Option<String>,
}

pub async fn execute(args: Args) -> Result<ExitCode, CliError> {
    if args.protocol != "stdio-jsonrpc" {
        return Err(CliError::from(anyhow::anyhow!(
            "unsupported --protocol `{}` (only `stdio-jsonrpc` is supported in this release)",
            args.protocol
        )));
    }

    let cwd = std::env::current_dir()?;
    let paths = ProjectPaths::discover(&cwd).map_err(|_| {
        CliError::from(anyhow::anyhow!(
            "no `.slave/` directory found at or above {} (run `slave init` first)",
            cwd.display()
        ))
    })?;

    let cfg = Config::load_or_default()?;

    // Validate runtime selection — `serve` always plumbs the host-rpc runner,
    // but we still accept the flag for symmetry with `run`. Anything other
    // than `host-rpc` is rejected so the user isn't silently surprised when
    // we ignore their `--runtime claude` (since the host is supplying the
    // model itself in serve mode).
    let runtime_kind = match args.runtime.as_deref() {
        Some("host-rpc") | Some("host_rpc") | None => slave_runner::RuntimeKind::HostRpc,
        Some(other) => {
            let kind = resolve_runtime_kind(Some(other), &cfg)?;
            if kind != slave_runner::RuntimeKind::HostRpc {
                return Err(CliError::from(anyhow::anyhow!(
                    "--runtime `{other}` is not valid for `serve` — the host supplies the model. \
                     Either omit --runtime or pass --runtime host-rpc."
                )));
            }
            kind
        }
    };

    let max_cost = match args.max_cost.as_deref() {
        Some(s) => Some(
            Decimal::from_str(s)
                .map_err(|e| CliError::from(anyhow::anyhow!("--max-cost `{s}`: {e}")))?,
        ),
        None => None,
    };

    // Status goes to STDERR so it can't corrupt the wire.
    eprintln!(
        "slave serve · protocol=stdio-jsonrpc · runtime={} · project={}",
        runtime_kind,
        paths.root.display()
    );
    if let Some(c) = &max_cost {
        eprintln!("  max_cost_usd = {c}");
    }

    let writer: Box<dyn tokio::io::AsyncWrite + Send + Unpin> = Box::new(tokio::io::stdout());
    let reader: Box<dyn tokio::io::AsyncRead + Send + Unpin> = Box::new(tokio::io::stdin());

    match orch_server::serve(&paths.root, max_cost, writer, reader).await {
        Ok(ServeOutcome::Done { branch, spent_usd, pr_url }) => {
            eprintln!(
                "slave serve · done · branch={branch} · spent=${spent_usd}{}",
                pr_url.map(|u| format!(" · pr={u}")).unwrap_or_default()
            );
            Ok(ExitCode::SUCCESS)
        }
        Ok(ServeOutcome::BlockedRfc { reason, rfc_path }) => {
            eprintln!(
                "slave serve · blocked_rfc · {} · see {}",
                reason,
                rfc_path.display()
            );
            // RFC-blocked is NOT a process failure — the host knows to surface it.
            Ok(ExitCode::SUCCESS)
        }
        Ok(ServeOutcome::Error { message, retriable }) => {
            eprintln!(
                "slave serve · error · {message}{}",
                if retriable { " (retriable)" } else { "" }
            );
            Ok(ExitCode::from(1))
        }
        Err(e) => Err(CliError::from(anyhow::anyhow!("serve failed: {e}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_unknown_protocol() {
        let args = Args {
            protocol: "websocket".into(),
            max_cost: None,
            runtime: None,
        };
        let err = execute(args).await.unwrap_err();
        assert!(err.to_string().contains("unsupported --protocol"));
    }

    #[tokio::test]
    async fn rejects_non_hostrpc_runtime() {
        let td = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(td.path().join(".slave")).unwrap();
        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(td.path()).unwrap();
        let args = Args {
            protocol: "stdio-jsonrpc".into(),
            max_cost: None,
            runtime: Some("mock".into()),
        };
        let res = execute(args).await;
        std::env::set_current_dir(prev).unwrap();
        let err = res.unwrap_err();
        assert!(
            err.to_string().contains("not valid for `serve`"),
            "got: {err}"
        );
    }
}
