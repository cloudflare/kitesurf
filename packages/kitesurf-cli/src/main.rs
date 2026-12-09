// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Command-line entry point that connects to the engine and starts playback.

mod access;
mod cli;
mod mcp;
mod oauth;
mod page_tools;
mod tls;

use kitesurf_playback::{play, FontSource, PlaybackOptions};
use std::{error::Error, io};
use tokio::io::AsyncBufReadExt;
use tokio_tungstenite::tungstenite;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn user_error(error: &(dyn Error + 'static)) -> String {
    let mut cause = Some(error);
    while let Some(err) = cause {
        if let Some(ws) = err.downcast_ref::<tungstenite::Error>() {
            return match ws {
                tungstenite::Error::Protocol(
                    tungstenite::error::ProtocolError::ResetWithoutClosingHandshake,
                )
                | tungstenite::Error::ConnectionClosed => {
                    "Connection to the Kitesurf server was lost. Check that it is still running, then try again.".into()
                }
                tungstenite::Error::Io(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionRefused | io::ErrorKind::TimedOut
                    ) =>
                {
                    "Could not reach the Kitesurf server. Check that it is running, then try again."
                        .into()
                }
                tungstenite::Error::Io(_) => {
                    "Connection to the Kitesurf server was lost. Check that it is still running, then try again.".into()
                }
                tungstenite::Error::Http(response) if response.status().as_u16() == 401 => {
                    "CDP authentication failed (HTTP 401). Run 'kitesurf login' again or check your API token.".into()
                }
                tungstenite::Error::Http(response) if response.status().as_u16() == 403 => {
                    "CDP access denied (HTTP 403). Check the selected account and Browser Rendering - Edit permission.".into()
                }
                tungstenite::Error::Http(response) if response.status().as_u16() == 429 => {
                    "Browser session limit or rate limit reached (HTTP 429). Try again later.".into()
                }
                tungstenite::Error::Http(response) => format!(
                    "Kitesurf server rejected the connection (HTTP {}).",
                    response.status()
                ),
                _ => format!("Could not connect to the Kitesurf server: {ws}"),
            };
        }
        if let Some(request) = err.downcast_ref::<reqwest::Error>() {
            if request.is_connect() || request.is_timeout() {
                let mut detail: &(dyn Error + 'static) = request;
                while let Some(source) = detail.source() {
                    detail = source;
                }
                return format!("Could not connect to the Kitesurf server: {detail}");
            }
            if let Some(status) = request.status() {
                return format!("Kitesurf server returned HTTP {status}.");
            }
        }
        cause = err.source();
    }
    error.to_string()
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("kitesurf: {}", user_error(error.as_ref()));
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--version") {
        println!("kitesurf {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "--help" | "-h"))
    {
        print!("{}", cli::HELP);
        return Ok(());
    }
    if let Some(command @ ("login" | "logout")) = args.first().map(String::as_str) {
        if args.len() != 1 {
            return Err(format!("Usage: kitesurf {command}").into());
        }
        return if command == "login" {
            oauth::login().await
        } else {
            oauth::logout().await
        };
    }
    let server_env = std::env::var("KITESURF_SERVER").ok();
    if args.first().is_some_and(|command| command == "mcp") {
        return match cli::parse_mcp(args.into_iter().skip(1), server_env.as_deref()) {
            Ok(backend) => run_mcp(backend).await,
            Err(message) => usage_error(&message),
        };
    }
    let options = match cli::parse(args, server_env.as_deref()) {
        Ok(Some(options)) => options,
        Ok(None) => {
            print!("{}", cli::HELP);
            return Ok(());
        }
        Err(message) => usage_error(&message),
    };
    run_playback(options).await
}

fn usage_error(message: &str) -> ! {
    eprintln!("{message}\nTry 'kitesurf --help' for more information.");
    std::process::exit(2);
}

// The MCP client waits on `initialize` while this connects, and stdout is its stream, so a
// login that does not work is replaced through the client, never in a browser opened here.
async fn run_mcp(backend: cli::Backend) -> Result<()> {
    let (saved, saved_oauth) = match access::Connection::resolve_saved(backend).await {
        Ok(connection) => {
            if connection.has_unencrypted_access_token() {
                eprintln!(
                    "warning: CF_ACCESS_TOKEN will be sent over an unencrypted HTTP/WS connection"
                );
            }
            (
                connection.connect_saved().await,
                connection.uses_saved_login(),
            )
        }
        Err(error) => (Err(error), false),
    };
    let replaceable = matches!(&saved, Err(error) if needs_sign_in(error.as_ref(), saved_oauth));
    let mut sign_in = replaceable.then(oauth::SignIn::new).transpose()?;
    let login = sign_in.as_mut().map(|oauth| mcp::Login {
        oauth,
        account: std::env::var("CLOUDFLARE_ACCOUNT_ID").ok(),
        handshake: std::time::Duration::from_secs(30),
        ask_again: std::time::Duration::from_secs(2),
        connect: |account: String, token: String| async move {
            let connection = access::Connection::browser_run(&account, &token)?;
            connection.connect_saved().await
        },
    });
    let input = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    mcp::serve(saved, login, input, tokio::io::stdout()).await
}

// Only a saved OAuth login can be replaced by signing in: one that is missing, cannot be
// refreshed, or that the endpoint rejects. An API token or a direct engine fails as before.
fn needs_sign_in(error: &(dyn Error + 'static), saved_oauth: bool) -> bool {
    let rejected = matches!(
        error.downcast_ref::<tungstenite::Error>(),
        Some(tungstenite::Error::Http(response)) if response.status().as_u16() == 401
    );
    error.is::<oauth::NoUsableLogin>() || (saved_oauth && rejected)
}

async fn run_playback(options: cli::Options) -> Result<()> {
    let cli::Options {
        url,
        backend,
        seconds,
        display,
        debug,
        mode,
        fps,
    } = options;
    let mut connection = access::Connection::resolve(backend).await?;
    if connection.has_unencrypted_access_token() {
        eprintln!("warning: CF_ACCESS_TOKEN will be sent over an unencrypted HTTP/WS connection");
    }
    if debug {
        eprintln!(
            "kitesurf: debug: connecting CDP WebSocket to {}",
            connection.websocket
        );
    }
    let ws = connection.connect().await?;
    // After connect: a rejected saved login is replaced, and fonts use the replacement's origin.
    let font_source = FontSource::new(connection.font_server.clone(), connection.font_client()?)?;
    let options = PlaybackOptions::new(url, mode, seconds, display, debug, fps)?;
    play(ws, options, font_source).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_websocket_has_a_readable_error() {
        let reset = tungstenite::Error::Protocol(
            tungstenite::error::ProtocolError::ResetWithoutClosingHandshake,
        );
        let message = user_error(&reset);
        assert!(message.contains("Connection to the Kitesurf server was lost"));
        assert!(!message.contains("Protocol"));

        let refused =
            tungstenite::Error::Io(std::io::Error::from(std::io::ErrorKind::ConnectionRefused));
        assert!(user_error(&refused).contains("Could not reach the Kitesurf server"));
    }

    #[test]
    fn only_a_missing_or_rejected_saved_oauth_login_is_replaced_by_signing_in() {
        let rejected = |status: u16| {
            let response = tungstenite::http::Response::builder().status(status);
            tungstenite::Error::Http(response.body(None).unwrap())
        };
        assert!(needs_sign_in(&oauth::NoUsableLogin, false));
        assert!(needs_sign_in(&rejected(401), true));
        assert!(!needs_sign_in(&rejected(401), false));
        assert!(!needs_sign_in(&rejected(403), true));
        let transient: Box<dyn Error> = "Could not refresh the saved Cloudflare login".into();
        assert!(!needs_sign_in(transient.as_ref(), true));
    }
}
