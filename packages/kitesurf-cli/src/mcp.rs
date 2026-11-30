// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `kitesurf mcp`: a stdio MCP server that knows no tools. It forwards `tools/list` and
//! `tools/call` to the endpoint's `Kitesurf.listTools` and `Kitesurf.callTool` over one connection.

use crate::access::CdpSocket;
use crate::Result;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::protocol::{frame::coding::CloseCode, CloseFrame};
use tokio_tungstenite::tungstenite::Message;

// 2025-03-26 is left out: it alone obliges a server to accept JSON-RPC batches, which this one
// refuses. A client that asks for it is offered the latest version instead.
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2024-11-05"];
const NO_TOOLS: &str = "This Kitesurf endpoint serves no tools.";
const NO_TOOL_LIST: &str = "Kitesurf.listTools returned no tool list.";
const CONNECTION_LOST: &str =
    "Connection to the Kitesurf server was lost. Restart the MCP server to reconnect.";
const LIST_TIMED_OUT: &str = "The Kitesurf server did not answer Kitesurf.listTools in time.";
const CALL_TIMED_OUT: &str = "The Kitesurf server did not answer the tool call in time.";
// The engine closes a connection after ten minutes without client CDP traffic, and the pages that
// tools open live on it; a model or its user can pause longer than that between calls.
const KEEPALIVE: Duration = Duration::from_secs(60);
// A listing is one cheap command, so an endpoint silent for this long will not answer it. A tool
// call drives pages and can run for minutes, so only a much longer silence ends it.
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
const CALL_TIMEOUT: Duration = Duration::from_secs(15 * 60);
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
}

impl Bridge {
    fn new(timing: Timing) -> Self {
        Self {
            timing,
            next_id: 0,
            pending: HashMap::new(),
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
            "initialize" => {
                let requested = params["protocolVersion"].as_str();
                let version = PROTOCOL_VERSIONS
                    .into_iter()
                    .find(|&version| Some(version) == requested)
                    .unwrap_or(PROTOCOL_VERSIONS[0]);
                self.forward(
                    Pending::Initialize(id, version),
                    "Kitesurf.listTools",
                    json!({}),
                )
            }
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
                    let params = json!({"name": name, "arguments": arguments});
                    self.forward(Pending::CallTool(id), "Kitesurf.callTool", params)
                }
                None => reject(id, INVALID_PARAMS, "tools/call requires a name"),
            },
            _ => reject(id, METHOD_NOT_FOUND, &format!("Method not found: {method}")),
        }
    }

    fn forward(&mut self, pending: Pending, method: &str, params: Value) -> Out {
        let wait = match pending {
            Pending::CallTool(_) => self.timing.call,
            Pending::Initialize(..) | Pending::ListTools(_) | Pending::Keepalive => {
                self.timing.list
            }
        };
        self.next_id += 1;
        self.pending
            .insert(self.next_id, (pending, Instant::now() + wait));
        Out::Cdp(json!({"id": self.next_id, "method": method, "params": params}).to_string())
    }

    fn keepalive(&mut self) -> Out {
        self.forward(Pending::Keepalive, "Browser.getVersion", json!({}))
    }

    fn cdp_message(&mut self, text: &str) -> Option<Value> {
        let reply: Value = serde_json::from_str(text).ok()?;
        let (pending, _) = self.pending.remove(&reply["id"].as_u64()?)?;
        let outcome = match &reply["error"] {
            Value::Null => Ok(&reply["result"]),
            error => Err(error),
        };
        match pending {
            Pending::Initialize(id, version) => Some(initialized(id, version, outcome)),
            Pending::ListTools(id) => Some(listed(id, outcome)),
            Pending::CallTool(id) => Some(called(id, outcome)),
            Pending::Keepalive => None,
        }
    }

    fn deadline(&self) -> Option<Instant> {
        self.pending.values().map(|(_, deadline)| *deadline).min()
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
        late.into_iter()
            .filter_map(|id| self.pending.remove(&id))
            .filter_map(|(pending, _)| match pending {
                Pending::Initialize(id, _) | Pending::ListTools(id) => {
                    Some(failure(id, INTERNAL_ERROR, LIST_TIMED_OUT))
                }
                Pending::CallTool(id) => Some(tool_error(id, CALL_TIMED_OUT.to_owned())),
                Pending::Keepalive => None,
            })
            .collect()
    }

    fn lost(&mut self) -> Vec<Value> {
        let requests = self.pending.drain().map(|(_, (pending, _))| pending);
        requests
            .filter_map(|pending| match pending {
                Pending::Initialize(id, _) | Pending::ListTools(id) | Pending::CallTool(id) => {
                    Some(failure(id, INTERNAL_ERROR, CONNECTION_LOST))
                }
                Pending::Keepalive => None,
            })
            .collect()
    }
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

fn initialized(id: Value, version: &str, outcome: Outcome) -> Value {
    let instructions = match outcome {
        Ok(listed) => listed["instructions"].clone(),
        Err(error) if not_found(error) => NO_TOOLS.into(),
        Err(error) => return failure(id, INTERNAL_ERROR, &listing_failed(error)),
    };
    let mut result = json!({
        "protocolVersion": version,
        "capabilities": {"tools": {}},
        "serverInfo": {"name": "kitesurf", "version": env!("CARGO_PKG_VERSION")},
    });
    if instructions.is_string() {
        result["instructions"] = instructions;
    }
    success(id, result)
}

fn listed(id: Value, outcome: Outcome) -> Value {
    let listed = match outcome {
        Ok(listed) if listed["tools"].is_array() => listed,
        Ok(_) => return failure(id, INTERNAL_ERROR, NO_TOOL_LIST),
        Err(error) if not_found(error) => return success(id, json!({"tools": []})),
        Err(error) => return failure(id, INTERNAL_ERROR, &listing_failed(error)),
    };
    let mut result = json!({"tools": listed["tools"]});
    if listed["nextCursor"].is_string() {
        result["nextCursor"] = listed["nextCursor"].clone();
    }
    success(id, result)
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

/// Serve MCP on `input` and `output` until the client closes `input`.
/// Returns an error once the endpoint closes `ws`, after answering the requests still pending.
pub async fn serve(
    ws: &mut CdpSocket,
    input: impl AsyncBufRead + Unpin,
    output: impl AsyncWrite + Unpin,
) -> Result<()> {
    bridge(ws, input, output, TIMING).await
}

async fn bridge(
    ws: &mut CdpSocket,
    input: impl AsyncBufRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
    timing: Timing,
) -> Result<()> {
    let mut state = Bridge::new(timing);
    let ended = relay(&mut state, ws, input, &mut output).await;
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
    input: impl AsyncBufRead + Unpin,
    output: &mut (impl AsyncWrite + Unpin),
) -> Result<()> {
    let keepalive = state.timing.keepalive;
    let mut lines = input.lines();
    let mut last_sent = Instant::now();
    loop {
        let deadline = state.deadline();
        let out = tokio::select! {
            line = lines.next_line() => match line? {
                Some(line) => state.client_line(&line),
                None => return Ok(()),
            },
            message = ws.next() => match message.ok_or(CONNECTION_LOST)?? {
                Message::Text(text) => state.cdp_message(&text).map(Out::Client),
                Message::Close(_) => return Err(CONNECTION_LOST.into()),
                _ => None,
            },
            () = tokio::time::sleep_until(last_sent + keepalive) => Some(state.keepalive()),
            () = tokio::time::sleep_until(deadline.unwrap_or(last_sent)), if deadline.is_some() => {
                for reply in state.expired(Instant::now()) {
                    write_line(output, &reply).await?;
                }
                None
            }
        };
        match out {
            Some(Out::Client(reply)) => write_line(output, &reply).await?,
            Some(Out::Cdp(command)) => {
                ws.send(Message::Text(command.into())).await?;
                last_sent = Instant::now();
            }
            None => {}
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
