// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `kitesurf mcp`: a stdio MCP server that knows no tools. It serves the endpoint's, through
//! `Kitesurf.listTools` and `Kitesurf.callTool`, and the open pages', through the `WebMCP` domain.

use crate::access::CdpSocket;
use crate::page_tools::{self, Effect, PageTools, Route};
use crate::Result;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncWrite, AsyncWriteExt, Lines};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::protocol::{frame::coding::CloseCode, CloseFrame};
use tokio_tungstenite::tungstenite::Message;

#[path = "mcp_sign_in.rs"]
mod sign_in;
pub use sign_in::Login;

// 2025-03-26 is left out: it alone obliges a server to accept JSON-RPC batches, which this one
// refuses. A client that asks for it is offered the latest version instead.
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2024-11-05"];
const NO_TOOLS: &str = "This Kitesurf endpoint serves no tools.";
const NO_TOOL_LIST: &str = "Kitesurf.listTools returned no tool list.";
const CONNECTION_LOST: &str =
    "Connection to the Kitesurf server was lost. Restart the MCP server to reconnect.";
const LIST_TIMED_OUT: &str = "The Kitesurf server did not answer Kitesurf.listTools in time.";
const CALL_TIMED_OUT: &str = "The Kitesurf server did not answer the tool call in time.";
const PAGE_TOOL_NOT_STARTED: &str = "The page's tool did not start.";
// The engine closes a connection after ten minutes without client CDP traffic, and the pages that
// tools open live on it; a model or its user can pause longer than that between calls.
const KEEPALIVE: Duration = Duration::from_secs(60);
// A listing is one cheap command, so an endpoint silent for this long will not answer it. A tool
// call drives pages and can run for minutes, so only a much longer silence ends it.
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
const CALL_TIMEOUT: Duration = Duration::from_secs(15 * 60);
// A page registers its tools one event at a time, so the client is told once per window. A
// change inside a window never extends it, or a page that keeps changing would never be told.
const LIST_CHANGED_DELAY: Duration = Duration::from_millis(100);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;

type Outcome<'a> = std::result::Result<&'a Value, &'a Value>;

enum Pending {
    Initialize(Value, &'static str),
    ListTools(Value),
    CallTool(Value),
    InvokeTool(Value),
    Watch,
    Keepalive,
}

enum Out {
    Client(Value),
    Cdp(String),
}

#[derive(Clone, Copy)]
struct Timing {
    keepalive: Duration,
    list: Duration,
    call: Duration,
}

const TIMING: Timing = Timing {
    keepalive: KEEPALIVE,
    list: LIST_TIMEOUT,
    call: CALL_TIMEOUT,
};

struct Bridge {
    timing: Timing,
    next_id: u64,
    pending: HashMap<u64, (Pending, Instant)>,
    pages: PageTools,
    // A page tool's result arrives as an event that names the invocation, after the command that
    // started it was answered.
    invocations: HashMap<String, (Value, Instant)>,
    ready: bool,
    list_changed: Option<Instant>,
}

impl Bridge {
    fn new(timing: Timing, ready: bool) -> Self {
        Self {
            timing,
            next_id: 0,
            pending: HashMap::new(),
            pages: PageTools::default(),
            invocations: HashMap::new(),
            ready,
            list_changed: None,
        }
    }

    fn client_line(&mut self, line: &str) -> Option<Out> {
        if line.trim().is_empty() {
            return None;
        }
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return Some(reject(Value::Null, PARSE_ERROR, "Parse error"));
        };
        match (message.get("id"), message["method"].as_str()) {
            (Some(id), Some(method)) => Some(self.request(id.clone(), method, &message["params"])),
            _ => unanswered(&message),
        }
    }

    fn request(&mut self, id: Value, method: &str, params: &Value) -> Out {
        match method {
            "initialize" => self.forward(
                Pending::Initialize(id, negotiated(params)),
                "Kitesurf.listTools",
                json!({}),
            ),
            "ping" => Out::Client(success(id, json!({}))),
            "tools/list" => {
                let page = match params["cursor"].as_str() {
                    Some(cursor) => json!({"cursor": cursor}),
                    None => json!({}),
                };
                self.forward(Pending::ListTools(id), "Kitesurf.listTools", page)
            }
            "tools/call" => match params["name"].as_str() {
                Some(name) => {
                    let arguments = params
                        .get("arguments")
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    self.call(id, name, arguments)
                }
                None => reject(id, INVALID_PARAMS, "tools/call requires a name"),
            },
            _ => reject(id, METHOD_NOT_FOUND, &format!("Method not found: {method}")),
        }
    }

    fn call(&mut self, id: Value, name: &str, arguments: Value) -> Out {
        match self.pages.route(name, &arguments) {
            Route::Page(session, params) => self.forward_on(
                Pending::InvokeTool(id),
                "WebMCP.invokeTool",
                params,
                Some(&session),
            ),
            Route::Gone => Out::Client(tool_error(id, page_tool_gone(name))),
            Route::Endpoint => {
                let params = json!({"name": name, "arguments": arguments});
                self.forward(Pending::CallTool(id), "Kitesurf.callTool", params)
            }
        }
    }

    fn forward(&mut self, pending: Pending, method: &str, params: Value) -> Out {
        self.forward_on(pending, method, params, None)
    }

    fn forward_on(
        &mut self,
        pending: Pending,
        method: &str,
        params: Value,
        session: Option<&str>,
    ) -> Out {
        let wait = match pending {
            Pending::CallTool(_) | Pending::InvokeTool(_) => self.timing.call,
            Pending::Initialize(..)
            | Pending::ListTools(_)
            | Pending::Watch
            | Pending::Keepalive => self.timing.list,
        };
        self.next_id += 1;
        self.pending
            .insert(self.next_id, (pending, Instant::now() + wait));
        let mut command = json!({"id": self.next_id, "method": method, "params": params});
        if let Some(session) = session {
            command["sessionId"] = session.into();
        }
        Out::Cdp(command.to_string())
    }

    fn keepalive(&mut self) -> Out {
        self.forward(Pending::Keepalive, "Browser.getVersion", json!({}))
    }

    fn cdp_message(&mut self, text: &str) -> Vec<Out> {
        let Ok(message) = serde_json::from_str::<Value>(text) else {
            return Vec::new();
        };
        match message["id"].as_u64() {
            Some(id) => self
                .cdp_reply(id, &message)
                .map(Out::Client)
                .into_iter()
                .collect(),
            None => self.cdp_event(&message),
        }
    }

    fn cdp_reply(&mut self, id: u64, reply: &Value) -> Option<Value> {
        let (pending, deadline) = self.pending.remove(&id)?;
        let outcome = match &reply["error"] {
            Value::Null => Ok(&reply["result"]),
            error => Err(error),
        };
        if let Pending::Initialize(..) | Pending::ListTools(_) = &pending {
            match outcome {
                Ok(listed) => {
                    let last_page = !listed["nextCursor"].is_string();
                    self.pages.endpoint_tools(&listed["tools"], last_page);
                }
                Err(error) if not_found(error) => self.pages.endpoint_tools(&Value::Null, true),
                Err(_) => {}
            }
        }
        match pending {
            Pending::Initialize(id, version) => {
                self.ready = true;
                Some(initialized(id, version, outcome))
            }
            Pending::ListTools(id) => Some(listed(id, outcome, self.pages.listing())),
            Pending::CallTool(id) => Some(called(id, outcome)),
            Pending::InvokeTool(id) => {
                match outcome.map(|started| started["invocationId"].as_str()) {
                    Ok(Some(invocation)) => {
                        self.invocations
                            .insert(invocation.to_owned(), (id, deadline));
                        None
                    }
                    Ok(None) => Some(tool_error(id, PAGE_TOOL_NOT_STARTED.to_owned())),
                    Err(error) => Some(tool_error(id, reason(error))),
                }
            }
            Pending::Watch | Pending::Keepalive => None,
        }
    }

    // Page tools come and go with the pages, so the client is told to list again, and a tab the
    // endpoint's tools open is watched as soon as this connection is attached to it.
    fn cdp_event(&mut self, event: &Value) -> Vec<Out> {
        if event["method"] == "WebMCP.toolResponded" {
            let invocation = event["params"]["invocationId"].as_str().unwrap_or_default();
            let answered = self.invocations.remove(invocation);
            let reply = answered.map(|(id, _)| success(id, page_tools::result(&event["params"])));
            return reply.map(Out::Client).into_iter().collect();
        }
        match self.pages.event(event) {
            Effect::Watch(session) => {
                vec![self.forward_on(Pending::Watch, "WebMCP.enable", json!({}), Some(&session))]
            }
            Effect::Changed if self.ready => {
                self.list_changed
                    .get_or_insert_with(|| Instant::now() + LIST_CHANGED_DELAY);
                Vec::new()
            }
            Effect::Changed | Effect::None => Vec::new(),
        }
    }

    fn announce_list_changed(&mut self) -> Out {
        self.list_changed = None;
        Out::Client(tools_changed())
    }

    fn deadline(&self) -> Option<Instant> {
        let commands = self.pending.values().map(|(_, deadline)| *deadline);
        let invocations = self.invocations.values().map(|(_, deadline)| *deadline);
        commands.chain(invocations).min()
    }

    // An endpoint can keep the socket open and stop answering; without this its client would
    // wait forever. A reply that arrives later finds nothing pending and is dropped.
    fn expired(&mut self, now: Instant) -> Vec<Value> {
        let late: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, (_, deadline))| *deadline <= now)
            .map(|(id, _)| *id)
            .collect();
        let overdue: Vec<String> = self
            .invocations
            .iter()
            .filter(|(_, (_, deadline))| *deadline <= now)
            .map(|(invocation, _)| invocation.clone())
            .collect();
        let commands = late
            .into_iter()
            .filter_map(|id| self.pending.remove(&id))
            .filter_map(|(pending, _)| match pending {
                Pending::Initialize(id, _) | Pending::ListTools(id) => {
                    Some(failure(id, INTERNAL_ERROR, LIST_TIMED_OUT))
                }
                Pending::CallTool(id) | Pending::InvokeTool(id) => {
                    Some(tool_error(id, CALL_TIMED_OUT.to_owned()))
                }
                Pending::Watch | Pending::Keepalive => None,
            })
            .collect::<Vec<_>>();
        let invocations = overdue
            .into_iter()
            .filter_map(|invocation| self.invocations.remove(&invocation))
            .map(|(id, _)| tool_error(id, CALL_TIMED_OUT.to_owned()));
        commands.into_iter().chain(invocations).collect()
    }

    fn lost(&mut self) -> Vec<Value> {
        let requests = self.pending.drain().map(|(_, (pending, _))| pending);
        let commands = requests
            .filter_map(|pending| match pending {
                Pending::Initialize(id, _)
                | Pending::ListTools(id)
                | Pending::CallTool(id)
                | Pending::InvokeTool(id) => Some(id),
                Pending::Watch | Pending::Keepalive => None,
            })
            .collect::<Vec<_>>();
        let invocations = self.invocations.drain().map(|(_, (id, _))| id);
        commands
            .into_iter()
            .chain(invocations)
            .map(|id| failure(id, INTERNAL_ERROR, CONNECTION_LOST))
            .collect()
    }
}

fn tools_changed() -> Value {
    json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"})
}

fn unanswered(message: &Value) -> Option<Out> {
    let notification = message["method"].is_string();
    let response = message.get("result").is_some() || message.get("error").is_some();
    if message.is_object() && (notification || response) {
        return None;
    }
    let id = message.get("id").cloned().unwrap_or(Value::Null);
    Some(reject(id, INVALID_REQUEST, "Invalid Request"))
}

fn reject(id: Value, code: i64, message: &str) -> Out {
    Out::Client(failure(id, code, message))
}

fn negotiated(params: &Value) -> &'static str {
    let requested = params["protocolVersion"].as_str();
    PROTOCOL_VERSIONS
        .into_iter()
        .find(|&version| Some(version) == requested)
        .unwrap_or(PROTOCOL_VERSIONS[0])
}

fn initialized(id: Value, version: &str, outcome: Outcome) -> Value {
    let instructions = match outcome {
        Ok(listed) => listed["instructions"].clone(),
        Err(error) if not_found(error) => NO_TOOLS.into(),
        Err(error) => return failure(id, INTERNAL_ERROR, &listing_failed(error)),
    };
    success(id, initialize_result(version, instructions))
}

fn initialize_result(version: &str, instructions: Value) -> Value {
    let mut result = json!({
        "protocolVersion": version,
        "capabilities": {"tools": {"listChanged": true}},
        "serverInfo": {"name": "kitesurf", "version": env!("CARGO_PKG_VERSION")},
    });
    if instructions.is_string() {
        result["instructions"] = instructions;
    }
    result
}

// The page's tools follow the endpoint's own, on the endpoint's last page, so a client that
// pages through the list sees each tool once.
fn listed(id: Value, outcome: Outcome, page_tools: Vec<Value>) -> Value {
    let (mut tools, next) = match outcome {
        Ok(listed) => match listed["tools"].as_array() {
            Some(tools) => (tools.clone(), &listed["nextCursor"]),
            None => return failure(id, INTERNAL_ERROR, NO_TOOL_LIST),
        },
        Err(error) if not_found(error) => (Vec::new(), &Value::Null),
        Err(error) => return failure(id, INTERNAL_ERROR, &listing_failed(error)),
    };
    if next.is_string() {
        return success(id, json!({"tools": tools, "nextCursor": next}));
    }
    tools.extend(page_tools);
    success(id, json!({"tools": tools}))
}

// A failed call is answered as a tool result: clients hand those to the model, which can
// recover, while some only log protocol errors.
fn called(id: Value, outcome: Outcome) -> Value {
    let text = match outcome {
        Ok(result) => return success(id, result.clone()),
        Err(error) if not_found(error) => NO_TOOLS.to_owned(),
        Err(error) => reason(error),
    };
    tool_error(id, text)
}

fn page_tool_gone(name: &str) -> String {
    format!("No open page offers {name} right now. List the tools again to see the ones on offer.")
}

fn tool_error(id: Value, text: String) -> Value {
    success(
        id,
        json!({"content": [{"type": "text", "text": text}], "isError": true}),
    )
}

fn not_found(error: &Value) -> bool {
    error["code"].as_i64() == Some(METHOD_NOT_FOUND)
}

fn reason(error: &Value) -> String {
    error["message"]
        .as_str()
        .map_or_else(|| error.to_string(), str::to_owned)
}

fn listing_failed(error: &Value) -> String {
    format!("Kitesurf.listTools failed: {}", reason(error))
}

fn success(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn failure(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// Serve MCP on `lines` and `output` until the client closes its input, first signing in by
/// `login` when `saved`, the saved login's connection, failed. Errors once the endpoint closes.
pub async fn serve<R, W, C, F>(
    saved: Result<CdpSocket>,
    login: Option<Login<'_, C>>,
    mut lines: Lines<R>,
    mut output: W,
) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
    C: FnOnce(String, String) -> F,
    F: Future<Output = Result<CdpSocket>>,
{
    let (mut ws, ready) = match (saved, login) {
        (Ok(ws), _) => (ws, false),
        (Err(error), Some(login)) => {
            let guidance = crate::user_error(error.as_ref());
            let ws = sign_in::sign_in(&mut lines, &mut output, login, guidance).await?;
            (ws, true)
        }
        (Err(error), None) => return Err(error),
    };
    bridge(&mut ws, lines, &mut output, TIMING, ready).await?;
    close(&mut ws).await;
    Ok(())
}

async fn bridge(
    ws: &mut CdpSocket,
    lines: Lines<impl AsyncBufRead + Unpin>,
    mut output: impl AsyncWrite + Unpin,
    timing: Timing,
    ready: bool,
) -> Result<()> {
    let mut state = Bridge::new(timing, ready);
    let ended = relay(&mut state, ws, lines, &mut output).await;
    if ended.is_err() {
        for reply in state.lost() {
            let _ = write_line(&mut output, &reply).await;
        }
    }
    ended
}

async fn relay(
    state: &mut Bridge,
    ws: &mut CdpSocket,
    mut lines: Lines<impl AsyncBufRead + Unpin>,
    output: &mut (impl AsyncWrite + Unpin),
) -> Result<()> {
    let keepalive = state.timing.keepalive;
    let mut last_sent = Instant::now();
    loop {
        let deadline = state.deadline();
        let changed = state.list_changed;
        let outs: Vec<Out> = tokio::select! {
            line = lines.next_line() => match line? {
                Some(line) => state.client_line(&line).into_iter().collect(),
                None => return Ok(()),
            },
            message = ws.next() => match message.ok_or(CONNECTION_LOST)?? {
                Message::Text(text) => state.cdp_message(&text),
                Message::Close(_) => return Err(CONNECTION_LOST.into()),
                _ => Vec::new(),
            },
            () = tokio::time::sleep_until(last_sent + keepalive) => vec![state.keepalive()],
            () = tokio::time::sleep_until(deadline.unwrap_or(last_sent)), if deadline.is_some() => {
                state.expired(Instant::now()).into_iter().map(Out::Client).collect()
            }
            () = tokio::time::sleep_until(changed.unwrap_or(last_sent)), if changed.is_some() => {
                vec![state.announce_list_changed()]
            }
        };
        for out in outs {
            match out {
                Out::Client(reply) => write_line(output, &reply).await?,
                Out::Cdp(command) => {
                    ws.send(Message::Text(command.into())).await?;
                    last_sent = Instant::now();
                }
            }
        }
    }
}

async fn write_line(output: &mut (impl AsyncWrite + Unpin), message: &Value) -> Result<()> {
    let mut line = message.to_string();
    line.push('\n');
    output.write_all(line.as_bytes()).await?;
    output.flush().await?;
    Ok(())
}

/// Close `ws` with a normal Close frame and wait briefly for the endpoint's.
/// The wait is bounded, so a silent endpoint cannot hold up exit.
pub async fn close(ws: &mut CdpSocket) {
    let frame = CloseFrame {
        code: CloseCode::Normal,
        reason: "".into(),
    };
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, async {
        if ws.close(Some(frame)).await.is_err() {
            return;
        }
        while let Some(Ok(message)) = ws.next().await {
            if matches!(message, Message::Close(_)) {
                break;
            }
        }
    })
    .await;
}

#[cfg(test)]
#[path = "mcp_tests.rs"]
mod tests;
