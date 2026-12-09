// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The sign-in `kitesurf mcp` runs when no saved login works: the client shows its user the
//! Cloudflare authorize URL by URL-mode elicitation, and the bridge starts once a login is saved.

use super::*;
use crate::oauth::{Authorized, SignIn};

const SIGN_IN_ATTEMPTS: u32 = 3;
// No person dismisses a request this fast, so a `cancel` inside this window is the client's
// own: one that is still starting answers before it can show anything.
const AUTOMATIC_CANCEL: Duration = Duration::from_secs(1);
// Only a reply, a message without a method, is matched to these ids: a client request that
// happens to reuse one is still the client's own.
pub(super) const SIGN_IN_REQUEST: &str = "kitesurf-sign-in";
pub(super) const ACCOUNT_REQUEST: &str = "kitesurf-account";
pub(super) const SIGN_IN: &str =
    "Sign in to Cloudflare so that Kitesurf can open pages with Browser Run in your account.";
pub(super) const CHOOSE: &str = "Choose the Cloudflare account Kitesurf should use.";
pub(super) const WAITING: &str = "Kitesurf is waiting for you to sign in to Cloudflare. Its tools appear once you have signed in.";
pub(super) const SIGN_IN_FIRST: &str = "Kitesurf has no tools until you sign in to Cloudflare. Finish the sign-in Kitesurf asked for, then list the tools again.";
pub(super) const DECLINED: &str = "Cloudflare sign-in was declined. Restart the MCP server to be asked again, or run 'kitesurf login' in a terminal first.";
pub(super) const TIMED_OUT: &str = "Cloudflare sign-in timed out after five minutes. Restart the MCP server to be asked again, or run 'kitesurf login' in a terminal first.";
pub(super) const NO_ACCOUNT: &str = "Several Cloudflare accounts are available and none was chosen. Set CLOUDFLARE_ACCOUNT_ID in the MCP server's environment, then restart it.";

// What signing in takes from the caller: the OAuth steps, CLOUDFLARE_ACCOUNT_ID, and how to
// connect with the new login, which the tests point at their fake endpoint.
pub struct Login<'a, C> {
    pub oauth: &'a mut SignIn,
    pub account: Option<String>,
    pub handshake: Duration,
    pub ask_again: Duration,
    pub connect: C,
}

struct Waiting<'a, R, W> {
    lines: &'a mut Lines<R>,
    output: &'a mut W,
    guidance: String,
    initialize_answered: bool,
}

enum Next<T> {
    Done(T),
    Message(Value),
}

pub(super) async fn sign_in<R, W, C, F>(
    lines: &mut Lines<R>,
    output: &mut W,
    login: Login<'_, C>,
    guidance: String,
) -> Result<CdpSocket>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
    C: FnOnce(String, String) -> F,
    F: Future<Output = Result<CdpSocket>>,
{
    let mut client = Waiting {
        lines,
        output,
        guidance,
        initialize_answered: false,
    };
    let handshake = login.handshake;
    let initialize = client
        .within(handshake, |message| {
            message["method"] == "initialize" && message.get("id").is_some()
        })
        .await?;
    let (id, params) = (initialize["id"].clone(), &initialize["params"]);
    let version = negotiated(params);
    // The declared capability decides, not the protocol version: a client can speak an older
    // version and still show a URL request, and it says so here.
    let elicitation = &params["capabilities"]["elicitation"];
    if !elicitation["url"].is_object() {
        client
            .write(&failure(id, INTERNAL_ERROR, &client.guidance))
            .await?;
        return Err(client.guidance.into());
    }
    let forms = elicitation["form"].is_object();
    let waiting = initialize_result(version, WAITING.into());
    client.write(&success(id, waiting)).await?;
    client.initialize_answered = true;
    client
        .within(handshake, |message| {
            message["method"] == "notifications/initialized"
        })
        .await?;

    let authorization = login.oauth.authorize().await?;
    let (id, url) = (authorization.id().to_owned(), authorization.url());
    let elicit = json!({"mode": "url", "elicitationId": id, "url": url, "message": SIGN_IN});
    let consented = client.consented(&elicit, login.ask_again, authorization.code());
    let code = tokio::time::timeout(login.oauth.deadline(), consented)
        .await
        .map_err(|_| TIMED_OUT)??;
    let authorized = client
        .meanwhile(login.oauth.authorized(&authorization, &code))
        .await?;
    // The browser step is over once the code is exchanged, so the client can close its link
    // prompt now, before it is asked for an account or the endpoint connects.
    let complete = json!({"jsonrpc": "2.0", "method": "notifications/elicitation/complete",
        "params": {"elicitationId": id}});
    client.write(&complete).await?;
    let account = match authorized.preselected(login.account.as_deref())? {
        Some(account) => account.to_owned(),
        None if forms => client.choose(&authorized).await?,
        None => return Err(NO_ACCOUNT.into()),
    };
    let (account, token) = login.oauth.save(authorized, &account)?;
    let ws = client.meanwhile((login.connect)(account, token)).await?;
    client.write(&tools_changed()).await?;
    Ok(ws)
}

impl<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin> Waiting<'_, R, W> {
    async fn write(&mut self, message: &Value) -> Result<()> {
        write_line(&mut *self.output, message).await
    }

    async fn request(&mut self, id: &str, params: Value) -> Result<()> {
        let request =
            json!({"jsonrpc": "2.0", "id": id, "method": "elicitation/create", "params": params});
        self.write(&request).await
    }

    // Reads the client until `work` ends, answering its requests on the way. What they cannot
    // answer, a notification or a reply to this server, ends the read early.
    async fn next<T>(&mut self, work: &mut (impl Future<Output = T> + Unpin)) -> Result<Next<T>> {
        loop {
            let line = tokio::select! {
                done = &mut *work => return Ok(Next::Done(done)),
                line = self.lines.next_line() => line?,
            };
            let Some(line) = line else {
                return Err(self.guidance.clone().into());
            };
            if let Some(message) = self.client_line(&line).await? {
                return Ok(Next::Message(message));
            }
        }
    }

    async fn client_line(&mut self, line: &str) -> Result<Option<Value>> {
        if line.trim().is_empty() {
            return Ok(None);
        }
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            self.write(&failure(Value::Null, PARSE_ERROR, "Parse error"))
                .await?;
            return Ok(None);
        };
        let reply = match (message.get("id"), message["method"].as_str()) {
            (Some(_), Some("initialize")) if !self.initialize_answered => return Ok(Some(message)),
            (Some(id), Some(method)) => answer(id.clone(), method, &message["params"]),
            _ => match unanswered(&message) {
                Some(Out::Client(reply)) => reply,
                _ => return Ok(Some(message)),
            },
        };
        self.write(&reply).await?;
        Ok(None)
    }

    async fn until(&mut self, wanted: impl Fn(&Value) -> bool) -> Result<Value> {
        loop {
            let next = self.next(&mut std::future::pending::<()>()).await?;
            if let Next::Message(message) = next {
                if wanted(&message) {
                    return Ok(message);
                }
            }
        }
    }

    // A client that stalls in the handshake would leave this server waiting for good. It ends
    // as it did before it could sign anyone in: with the guidance for the missing login.
    async fn within(&mut self, limit: Duration, wanted: impl Fn(&Value) -> bool) -> Result<Value> {
        let waited = tokio::time::timeout(limit, self.until(wanted)).await;
        match waited {
            Ok(message) => message,
            Err(_) => Err(self.guidance.clone().into()),
        }
    }

    async fn meanwhile<T>(&mut self, work: impl Future<Output = Result<T>>) -> Result<T> {
        tokio::pin!(work);
        loop {
            if let Next::Done(done) = self.next(&mut work).await? {
                return done;
            }
        }
    }

    // The client's `accept` only means its user agreed to open the link, so the wait goes on
    // until the callback brings the code. An automatic `cancel` is asked again after a pause.
    async fn consented(
        &mut self,
        elicit: &Value,
        pause: Duration,
        code: impl Future<Output = Result<String>>,
    ) -> Result<String> {
        tokio::pin!(code);
        for attempt in 1..=SIGN_IN_ATTEMPTS {
            let request = match attempt {
                1 => SIGN_IN_REQUEST.to_owned(),
                _ => format!("{SIGN_IN_REQUEST}-{attempt}"),
            };
            self.request(&request, elicit.clone()).await?;
            let asked = Instant::now();
            let action = loop {
                match self.next(&mut code).await? {
                    Next::Done(code) => return code,
                    Next::Message(message) if replies_to(&message, &request) => {
                        break message["result"]["action"].clone();
                    }
                    Next::Message(_) => {}
                }
            };
            if action == "accept" {
                break;
            }
            let automatic = action == "cancel" && asked.elapsed() < AUTOMATIC_CANCEL;
            if !automatic || attempt == SIGN_IN_ATTEMPTS {
                return Err(DECLINED.into());
            }
            if let Some(code) = self.paused(pause, &mut code).await? {
                return code;
            }
        }
        loop {
            if let Next::Done(code) = self.next(&mut code).await? {
                return code;
            }
        }
    }

    async fn paused<T>(
        &mut self,
        pause: Duration,
        code: &mut (impl Future<Output = T> + Unpin),
    ) -> Result<Option<T>> {
        let mut waited = std::pin::pin!(async {
            tokio::select! {
                code = code => Some(code),
                () = tokio::time::sleep(pause) => None,
            }
        });
        loop {
            if let Next::Done(ended) = self.next(&mut waited).await? {
                return Ok(ended);
            }
        }
    }

    async fn choose(&mut self, authorized: &Authorized) -> Result<String> {
        let choices: Vec<Value> = authorized
            .accounts()
            .map(|(id, name)| json!({"const": id, "title": name}))
            .collect();
        let account = json!({"type": "string", "title": "Cloudflare account", "oneOf": choices});
        let schema =
            json!({"type": "object", "properties": {"account": account}, "required": ["account"]});
        let form = json!({"mode": "form", "message": CHOOSE, "requestedSchema": schema});
        self.request(ACCOUNT_REQUEST, form).await?;
        let reply = self
            .until(|message| replies_to(message, ACCOUNT_REQUEST))
            .await?;
        let result = &reply["result"];
        let chosen = result["content"]["account"]
            .as_str()
            .filter(|_| result["action"] == "accept");
        let offered = |id: &&str| authorized.accounts().any(|(account, _)| account == *id);
        chosen
            .filter(offered)
            .map(str::to_owned)
            .ok_or_else(|| NO_ACCOUNT.into())
    }
}

fn replies_to(message: &Value, id: &str) -> bool {
    message["method"].is_null() && message["id"] == id
}

fn answer(id: Value, method: &str, params: &Value) -> Value {
    match method {
        "initialize" => success(id, initialize_result(negotiated(params), WAITING.into())),
        "ping" => success(id, json!({})),
        "tools/list" => success(id, json!({"tools": []})),
        "tools/call" => tool_error(id, SIGN_IN_FIRST.to_owned()),
        _ => failure(id, METHOD_NOT_FOUND, &format!("Method not found: {method}")),
    }
}
