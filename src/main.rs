//! Proxenos: MCP delegation between coding-agent CLIs.

mod background;
mod catalog;
mod client;
mod delegation;
mod discovery;
mod doctor;
#[cfg(test)]
mod embed_icons;
mod envelope;
mod integrate;
mod mcp;
mod platform;
mod providers;
mod roles;
mod sessions;
mod state;
mod supervise;
mod tools;
mod usage;
#[cfg(test)]
mod winres;

// Edition 2024 requires `unsafe` on an extern block. This block declares no symbols and runs no
// unsafe operation: it only asks the linker to include `proxenos-resources.o` from the build
// script's native search path. `cfg(not(test))` keeps that object out of this binary's unit-test
// executable. `cargo::rustc-link-arg-bin` would have linked it into that executable as well.
#[cfg(all(windows, not(test)))]
#[allow(unsafe_code)]
#[link(
    name = "proxenos-resources.o",
    kind = "static",
    modifiers = "+verbatim"
)]
unsafe extern "C" {}

use std::ffi::OsString;
use std::io::Write;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use client::Client;

const USAGE: &str = "usage: proxenos --version\n       proxenos mcp --client <claude|codex|antigravity|kimi|grok|copilot>\n       proxenos integrate <claude-code|codex|antigravity> [--remove]\n       proxenos doctor [--json]";
const AGENT_GUIDE: &str =
    "  Agent guide at https://github.com/mateusz-klatt/proxenos/blob/main/docs/agent-guide.md\n";

/// How long the runtime may take to stop once serving has ended.
const RUNTIME_STOPS_WITHIN: Duration = Duration::from_millis(500);

type IntegrationAction = fn() -> Result<String, integrate::IntegrateError>;

enum Command<'a> {
    Version,
    Mcp(&'a str),
    Integrate(IntegrationAction),
    RemoveIntegration(IntegrationAction),
    Doctor { json: bool },
}

fn parse(args: &[OsString]) -> Option<Command<'_>> {
    let args: Vec<&str> = args.iter().map(|arg| arg.to_str()).collect::<Option<_>>()?;
    match args.as_slice() {
        ["--version" | "version"] => Some(Command::Version),
        &["mcp", "--client", name] => Some(Command::Mcp(name)),
        ["integrate", "claude-code"] => Some(Command::Integrate(integrate::integrate_claude_code)),
        ["integrate", "claude-code", "--remove"] => {
            Some(Command::RemoveIntegration(integrate::remove_claude_code))
        }
        ["integrate", "codex"] => Some(Command::Integrate(integrate::integrate_codex)),
        ["integrate", "codex", "--remove"] => {
            Some(Command::RemoveIntegration(integrate::remove_codex))
        }
        ["integrate", "antigravity"] => Some(Command::Integrate(integrate::integrate_antigravity)),
        ["integrate", "antigravity", "--remove"] => {
            Some(Command::RemoveIntegration(integrate::remove_antigravity))
        }
        ["doctor"] => Some(Command::Doctor { json: false }),
        ["doctor", "--json"] => Some(Command::Doctor { json: true }),
        _ => None,
    }
}

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match parse(&args) {
        Some(Command::Version) => {
            let line = format!("proxenos {}\n", env!("CARGO_PKG_VERSION"));
            emit(true, &line, None)
        }
        Some(Command::Mcp(name)) => match Client::parse(name) {
            Some(client) => serve(client),
            None => {
                eprintln!("proxenos: unsupported MCP client {name:?}\n{USAGE}");
                ExitCode::from(2)
            }
        },
        Some(command @ (Command::Integrate(action) | Command::RemoveIntegration(action))) => {
            match action() {
                Ok(mut message) => {
                    if matches!(command, Command::Integrate(_)) {
                        message.push_str(AGENT_GUIDE);
                    }
                    emit(true, &message, None)
                }
                Err(error) => emit(false, "", Some(&format!("proxenos: {error}"))),
            }
        }
        Some(Command::Doctor { json }) => {
            let (ok, output) = doctor::run(json);
            emit(ok, &output, None)
        }
        None => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn emit(ok: bool, stdout: &str, stderr: Option<&str>) -> ExitCode {
    if let Some(error) = stderr {
        eprintln!("{error}");
    }
    // Standard output carries the MCP protocol in `mcp` mode, so nothing reaches it through a
    // print macro (the lint denies that): every write to it is explicit.
    if std::io::stdout().write_all(stdout.as_bytes()).is_ok() && ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn build_runtime() -> tokio::runtime::Runtime {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder.enable_all();
    #[cfg(feature = "test-tools")]
    if let Some(limit) = std::env::var("PROXENOS_TEST_MAX_BLOCKING_THREADS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&n| n > 0)
    {
        builder.max_blocking_threads(limit);
    }
    builder.build().expect("the async runtime starts")
}

fn serve(client: Client) -> ExitCode {
    eprintln!("proxenos: serving MCP for {}", client.name());
    let runtime = build_runtime();
    let served = runtime.block_on(mcp::serve(tools::Registry::new(client)));
    let stopping = Instant::now();
    let code = match served {
        mcp::Served::Ended => ExitCode::SUCCESS,
        mcp::Served::Failed(reason) => {
            // A cleanup diagnostic can already be blocked writing to this same stream.
            let report = runtime.spawn_blocking(move || {
                let _ = writeln!(std::io::stderr().lock(), "proxenos: {reason}");
            });
            runtime.block_on(async {
                let _ = tokio::time::timeout(RUNTIME_STOPS_WITHIN, report).await;
            });
            ExitCode::FAILURE
        }
    };
    // A client can leave an output pipe full, including standard error.
    runtime.shutdown_timeout(RUNTIME_STOPS_WITHIN.saturating_sub(stopping.elapsed()));
    code
}
