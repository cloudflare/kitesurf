// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::sign_in::{
    ACCOUNT_REQUEST, CHOOSE, DECLINED, NO_ACCOUNT, SIGN_IN, SIGN_IN_FIRST, SIGN_IN_REQUEST,
    TIMED_OUT, WAITING,
};
use super::*;
use crate::oauth::tests::{form, mock_sign_in, saved_account, ACCOUNT};
use crate::oauth::NoUsableLogin;
use std::cell::RefCell;
use std::net::SocketAddr;
use tokio::io::{AsyncBufReadExt, BufReader, DuplexStream};
use tokio::net::TcpListener;

const TEST_TIMEOUT: Duration = Duration::from_secs(10);
const INSTRUCTIONS: &str = "Open a page with navigate, then act on it with do.";

// `None` drops the connection and `Some(Value::Null)` leaves the command unanswered. An array is
// sent in order, and its one message without a method is the reply.
type Answer = fn(&str, &Value, Option<&str>) -> Option<Value>;

fn tools() -> Value {
    json!([{
        "name": "navigate",
        "description": "Open a URL in a new tab.",
        "inputSchema": {"type": "object", "properties": {"url": {"type": "string"}}},
    }])
}

fn tools_endpoint(method: &str, params: &Value, _: Option<&str>) -> Option<Value> {
    Some(match method {
        "Kitesurf.listTools" => json!({"result": {"instructions": INSTRUCTIONS, "tools": tools()}}),
        "Kitesurf.callTool" if params["name"] == "fail" => {
            json!({"error": {"code": -32000, "message": "the tab was closed"}})
        }
        "Kitesurf.callTool" => json!({"result": called_result(params)}),
        _ => json!({"result": {}}),
    })
}

fn called_result(params: &Value) -> Value {
    json!({
        "content": [{"type": "text", "text": params.to_string()}],
        "isError": false,
        "_meta": {"steps": [1, 2]},
    })
}

fn bare_endpoint(method: &str, _: &Value, _: Option<&str>) -> Option<Value> {
    Some(json!({"error": {"code": -32601, "message": format!("'{method}' wasn't found")}}))
}

fn failing_endpoint(_: &str, _: &Value, _: Option<&str>) -> Option<Value> {
    Some(json!({"error": {"code": -32000, "message": "tool server unavailable"}}))
}

// Answers keepalives and nothing else, as an engine whose socket stays up after it has stopped
// serving its tools.
fn silent_endpoint(method: &str, _: &Value, _: Option<&str>) -> Option<Value> {
    Some(match method {
        "Browser.getVersion" => json!({"result": {}}),
        _ => Value::Null,
    })
}

fn paged_endpoint(method: &str, params: &Value, _: Option<&str>) -> Option<Value> {
    Some(match (method, params["cursor"].as_str()) {
        ("Kitesurf.listTools", None) => {
            json!({"result": {"tools": tools(), "nextCursor": "page-2"}})
        }
        ("Kitesurf.listTools", Some(_)) => json!({"result": {"tools": []}}),
        _ => json!({"result": {}}),
    })
}

fn listless_endpoint(_: &str, _: &Value, _: Option<&str>) -> Option<Value> {
    Some(json!({"result": {"instructions": INSTRUCTIONS}}))
}

// Answers like `tools_endpoint` until it sees `method`, then drops the connection without a
// Close frame, as a restarted engine or a dropped network does.
fn dropping_endpoint(method: &str, params: &Value, session: Option<&str>) -> Option<Value> {
    let drops = ["Kitesurf.callTool", "Browser.getVersion"];
    (!drops.contains(&method))
        .then(|| tools_endpoint(method, params, session))
        .flatten()
}

const SHOP: &str = "https://shop.example/";
const MALL: &str = "https://mall.example/";
// The page answers `search` with its input, fails `book`, cancels `pay` and never answers
// `track`: one tool for each way an invocation can end.
const PAGE_TOOLS: [&str; 4] = ["search", "book", "pay", "track"];
// A page that registers a tool again on every render: the renders come closer together than
// the bridge's window is long, and go on for several windows before the call that began them ends.
const RENDERS: usize = 8;
const RENDER_PAUSE: u64 = 40;

fn endpoint_tool(name: &str) -> Value {
    json!({"name": name, "description": format!("The endpoint's {name}."), "inputSchema": {}})
}

// The endpoint names one of its own tools as the bridge would name the page's `search`, and
// pages its listing, so the tests see both where page tools go and that the endpoint's win.
fn first_tools() -> Value {
    json!([endpoint_tool("navigate"), endpoint_tool("page_search")])
}

fn last_tools() -> Value {
    json!([endpoint_tool("reload"), endpoint_tool("close")])
}

// A tab's session and frame are named after its URL, so the fake answers commands on any tab
// without keeping state.
fn session_of(url: &str) -> String {
    url.trim_start_matches("https://")
        .trim_end_matches('/')
        .to_owned()
}

fn frame_of(session: &str) -> String {
    format!("{session} main frame")
}

fn pages_endpoint(method: &str, params: &Value, session: Option<&str>) -> Option<Value> {
    let url = params["arguments"]["url"].as_str().unwrap_or_default();
    let (tab, called) = (session_of(url), json!({"result": called_result(params)}));
    Some(match (method, params["name"].as_str()) {
        ("Kitesurf.listTools", _) if params["cursor"].is_null() => {
            json!({"result": {"tools": first_tools(), "nextCursor": "more"}})
        }
        ("Kitesurf.listTools", _) => json!({"result": {"tools": last_tools()}}),
        ("Kitesurf.callTool", Some("navigate")) => json!([
            {"method": "Target.attachedToTarget", "params": {
                "sessionId": tab, "targetInfo": {"type": "page", "url": url},
            }},
            {"method": "Page.frameNavigated", "sessionId": tab, "params": {
                "frame": {"id": frame_of(&tab), "url": url},
            }},
            called,
        ]),
        ("Kitesurf.callTool", Some("reload")) => json!([
            {"method": "WebMCP.toolsRemoved", "sessionId": tab, "params": {
                "tools": [{"name": "search", "frameId": frame_of(&tab)}],
            }},
            called,
        ]),
        ("Kitesurf.callTool", Some("close")) => json!([
            {"method": "Target.detachedFromTarget", "params": {"sessionId": tab}},
            called,
        ]),
        ("Kitesurf.callTool", Some("render")) => {
            let live = json!({"name": "live", "description": "", "frameId": frame_of(&tab)});
            let added = json!({"method": "WebMCP.toolsAdded", "sessionId": tab, "params": {
                "tools": [live],
            }});
            let render = || [added.clone(), json!({"pause": RENDER_PAUSE})];
            let mut messages: Vec<Value> = (0..RENDERS).flat_map(|_| render()).collect();
            messages.push(called);
            Value::Array(messages)
        }
        ("Kitesurf.callTool", Some("drop")) => return None,
        ("Kitesurf.callTool", _) => called,
        ("WebMCP.enable", _) => enabled(session.unwrap()),
        ("WebMCP.invokeTool", _) => invoked(params, session.unwrap()),
        _ => json!({"result": {}}),
    })
}

// Each tool comes in an event of its own, as a page registers them one at a time, so the
// bridge has a burst of changes to announce once.
fn enabled(session: &str) -> Value {
    let added = PAGE_TOOLS.map(|name| {
        let description = format!("The page's {name}.");
        let mut tool =
            json!({"name": name, "description": description, "frameId": frame_of(session)});
        if name == "search" {
            tool["description"] = "Searches the catalog.".into();
            tool["inputSchema"] = json!({"type": "object", "properties": {"query": {}}});
            tool["annotations"] = json!({"readOnly": true});
        }
        json!({"method": "WebMCP.toolsAdded", "sessionId": session, "params": {"tools": [tool]}})
    });
    let mut messages = vec![json!({"result": {}})];
    messages.extend(added);
    Value::Array(messages)
}

fn invoked(params: &Value, session: &str) -> Value {
    let tool = params["toolName"].as_str().unwrap_or_default();
    let invocation = format!("{session} {tool}");
    let mut responded = match tool {
        "search" => {
            let text = params.to_string();
            json!({"status": "Completed", "output": {"content": [{"type": "text", "text": text}]}})
        }
        "book" => json!({"status": "Error", "errorText": "No seats left."}),
        "pay" => json!({"status": "Canceled"}),
        _ => return json!({"result": {"invocationId": invocation}}),
    };
    responded["invocationId"] = invocation.clone().into();
    json!([
        {"result": {"invocationId": invocation}},
        {"method": "WebMCP.toolInvoked", "sessionId": session, "params": {
            "invocationId": invocation,
        }},
        {"method": "WebMCP.toolResponded", "sessionId": session, "params": responded},
    ])
}

fn webmcp_less_endpoint(method: &str, params: &Value, session: Option<&str>) -> Option<Value> {
    if method.starts_with("WebMCP.") {
        let missing = format!("'{method}' wasn't found");
        return Some(json!({"error": {"code": -32601, "message": missing}}));
    }
    pages_endpoint(method, params, session)
}

async fn endpoint(answer: Answer) -> (CdpSocket, tokio::task::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/devtools/browser", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let mut commands = Vec::new();
        while let Some(Ok(Message::Text(text))) = socket.next().await {
            let command: Value = serde_json::from_str(&text).unwrap();
            commands.push(command.clone());
            let method = command["method"].as_str().unwrap();
            let Some(answered) = answer(method, &command["params"], command["sessionId"].as_str())
            else {
                break;
            };
            let event = json!({"method": "Target.targetInfoChanged", "params": {}});
            let messages = match answered {
                Value::Null => continue,
                Value::Array(messages) => messages,
                reply => vec![event, reply],
            };
            for mut message in messages {
                if let Some(pause) = message["pause"].as_u64() {
                    tokio::time::sleep(Duration::from_millis(pause)).await;
                    continue;
                }
                if message.get("method").is_none() {
                    message["id"] = command["id"].clone();
                }
                let text = message.to_string();
                socket.send(Message::Text(text.into())).await.unwrap();
            }
        }
        commands
    });
    let (ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    (ws, server)
}

struct Client {
    input: DuplexStream,
    output: Lines<BufReader<DuplexStream>>,
    received: Vec<String>,
}

impl Client {
    async fn send(&mut self, message: Value) {
        let line = format!("{message}\n");
        self.input.write_all(line.as_bytes()).await.unwrap();
    }

    async fn next(&mut self) -> Option<Value> {
        let line = self.output.next_line().await.unwrap()?;
        self.received.push(line.clone());
        Some(serde_json::from_str(&line).unwrap())
    }

    async fn reply(&mut self) -> Value {
        self.next().await.expect("the bridge should answer")
    }

    async fn request(&mut self, id: Value, method: &str, params: Value) -> Value {
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.send(request).await;
        self.reply().await
    }

    async fn start(&mut self) {
        let initialized = self.request(json!(0), "initialize", json!({})).await;
        assert!(initialized["result"].is_object(), "{initialized}");
        let notification = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        self.send(notification).await;
    }

    async fn call(&mut self, id: u64, name: &str, arguments: Value) -> Value {
        let params = json!({"name": name, "arguments": arguments});
        let called = self.request(json!(id), "tools/call", params).await;
        assert_eq!(called["id"], id, "{called}");
        called["result"].clone()
    }

    async fn last_page(&mut self, id: u64) -> Value {
        let cursor = json!({"cursor": "more"});
        let listed = self.request(json!(id), "tools/list", cursor).await;
        listed["result"]["tools"].clone()
    }

    async fn open(&mut self, id: u64, url: &str) {
        let opened = self.call(id, "navigate", json!({"url": url})).await;
        assert_eq!(opened["isError"], false, "{opened}");
        assert_eq!(self.reply().await, list_changed());
    }

    // Silence can only be shown by waiting; several times the debounce leaves room for a
    // notification the bridge should not send.
    async fn quiet(&mut self) {
        let next = tokio::time::timeout(LIST_CHANGED_DELAY * 3, self.next()).await;
        assert!(
            next.is_err(),
            "the bridge should say nothing more: {next:?}"
        );
    }
}

fn list_changed() -> Value {
    json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"})
}

fn names(tools: &Value) -> Vec<&str> {
    let tools = tools.as_array().unwrap().iter();
    tools.map(|tool| tool["name"].as_str().unwrap()).collect()
}

fn failed(text: &str) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": true})
}

// Runs the bridge against a fake endpoint while `script` plays the MCP client; the bridge's
// input closes when `script` returns. Yields the bridge's result and the CDP commands it sent.
async fn session<F: Future<Output = ()>>(
    answer: Answer,
    keepalive: Duration,
    script: impl FnOnce(Client) -> F,
) -> (Result<()>, Vec<Value>) {
    let timing = Timing {
        keepalive,
        ..TIMING
    };
    timed_session(answer, timing, script).await
}

async fn timed_session<F: Future<Output = ()>>(
    answer: Answer,
    timing: Timing,
    script: impl FnOnce(Client) -> F,
) -> (Result<()>, Vec<Value>) {
    let (mut ws, endpoint) = endpoint(answer).await;
    let (input, bridge_input) = tokio::io::duplex(1 << 16);
    let (bridge_output, output) = tokio::io::duplex(1 << 16);
    let client = Client {
        input,
        output: BufReader::new(output).lines(),
        received: Vec::new(),
    };
    let bridge_input = BufReader::new(bridge_input).lines();
    let served = bridge(&mut ws, bridge_input, bridge_output, timing, false);
    let (served, ()) =
        tokio::time::timeout(TEST_TIMEOUT, async { tokio::join!(served, script(client)) })
            .await
            .expect("the session should end");
    drop(ws);
    (served, endpoint.await.unwrap())
}

fn methods(commands: &[Value]) -> Vec<&str> {
    commands
        .iter()
        .map(|command| command["method"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn initialize_serves_the_endpoint_instructions() {
    let (served, commands) = session(tools_endpoint, KEEPALIVE, |mut client| async move {
        let initialize = json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1"},
        });
        assert_eq!(
            client.request(json!(1), "initialize", initialize).await,
            json!({"jsonrpc": "2.0", "id": 1, "result": {
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {"listChanged": true}},
                "serverInfo": {"name": "kitesurf", "version": env!("CARGO_PKG_VERSION")},
                "instructions": INSTRUCTIONS,
            }})
        );
        client
            .send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
        for (requested, answered) in [
            ("2024-11-05", "2024-11-05"),
            ("2025-03-26", PROTOCOL_VERSIONS[0]),
            ("2099-01-01", PROTOCOL_VERSIONS[0]),
        ] {
            let params = json!({"protocolVersion": requested});
            let reply = client.request(json!("again"), "initialize", params).await;
            assert_eq!(reply["result"]["protocolVersion"], answered);
        }
    })
    .await;
    served.unwrap();
    assert_eq!(methods(&commands), ["Kitesurf.listTools"; 4]);
    assert_eq!(commands[0]["params"], json!({}));
    assert!(commands[0].get("sessionId").is_none());
}

#[tokio::test]
async fn tools_and_results_pass_through_unchanged() {
    let (served, commands) = session(tools_endpoint, KEEPALIVE, |mut client| async move {
        let listed = client.request(json!(1), "tools/list", json!({})).await;
        assert_eq!(
            listed,
            json!({"jsonrpc": "2.0", "id": 1, "result": {"tools": tools()}})
        );
        let navigate = json!({"name": "navigate", "arguments": {"url": "https://example.com/"}});
        let bare = json!({"name": "navigate"});
        for (id, params) in [(json!("a"), &navigate), (json!(2), &bare)] {
            let call =
                json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params});
            client.send(call).await;
        }
        let first = client.reply().await;
        assert_eq!(first["id"], "a");
        assert_eq!(first["result"], called_result(&navigate));
        let second = client.reply().await;
        assert_eq!(second["id"], 2);
        let defaulted = json!({"name": "navigate", "arguments": {}});
        assert_eq!(second["result"], called_result(&defaulted));
    })
    .await;
    served.unwrap();
    assert_eq!(
        methods(&commands),
        [
            "Kitesurf.listTools",
            "Kitesurf.callTool",
            "Kitesurf.callTool"
        ]
    );
}

#[tokio::test]
async fn an_endpoint_without_the_methods_serves_no_tools() {
    let (served, commands) = session(bare_endpoint, KEEPALIVE, |mut client| async move {
        let initialized = client.request(json!(1), "initialize", json!({})).await;
        assert_eq!(initialized["result"]["instructions"], NO_TOOLS);
        assert_eq!(
            initialized["result"]["capabilities"],
            json!({"tools": {"listChanged": true}})
        );
        let listed = client.request(json!(2), "tools/list", json!({})).await;
        assert_eq!(listed["result"], json!({"tools": []}));
        let params = json!({"name": "navigate", "arguments": {}});
        let called = client.request(json!(3), "tools/call", params).await;
        assert_eq!(
            called["result"],
            json!({"content": [{"type": "text", "text": NO_TOOLS}], "isError": true})
        );
    })
    .await;
    served.unwrap();
    assert_eq!(
        methods(&commands),
        [
            "Kitesurf.listTools",
            "Kitesurf.listTools",
            "Kitesurf.callTool"
        ]
    );
}

#[tokio::test]
async fn endpoint_errors_reach_the_client() {
    let (served, _) = session(failing_endpoint, KEEPALIVE, |mut client| async move {
        for (id, method) in [(1, "initialize"), (2, "tools/list")] {
            let reply = client.request(json!(id), method, json!({})).await;
            assert_eq!(
                reply,
                json!({"jsonrpc": "2.0", "id": id, "error": {
                    "code": INTERNAL_ERROR,
                    "message": "Kitesurf.listTools failed: tool server unavailable",
                }})
            );
        }
    })
    .await;
    served.unwrap();
    let (served, _) = session(tools_endpoint, KEEPALIVE, |mut client| async move {
        let params = json!({"name": "fail", "arguments": {}});
        let called = client.request(json!(1), "tools/call", params).await;
        assert_eq!(
            called["result"],
            json!({"content": [{"type": "text", "text": "the tab was closed"}], "isError": true})
        );
    })
    .await;
    served.unwrap();
}

#[tokio::test]
async fn malformed_and_unknown_requests_get_json_rpc_errors() {
    let (served, commands) = session(tools_endpoint, KEEPALIVE, |mut client| async move {
        let cases = [
            ("{not json", Value::Null, PARSE_ERROR),
            ("[]", Value::Null, INVALID_REQUEST),
            (r#"{"jsonrpc":"2.0","id":4}"#, json!(4), INVALID_REQUEST),
            (
                r#"{"jsonrpc":"2.0","id":5,"method":"resources/list"}"#,
                json!(5),
                METHOD_NOT_FOUND,
            ),
            (
                r#"{"jsonrpc":"2.0","id":6,"method":"tools/call"}"#,
                json!(6),
                INVALID_PARAMS,
            ),
        ];
        for (line, id, code) in cases {
            client
                .input
                .write_all(format!("{line}\n\n").as_bytes())
                .await
                .unwrap();
            let reply = client.reply().await;
            assert_eq!(
                (&reply["id"], &reply["error"]["code"]),
                (&id, &json!(code)),
                "{line}"
            );
        }
        let cancelled = json!({"jsonrpc": "2.0", "method": "notifications/cancelled"});
        client.send(cancelled).await;
        client
            .send(json!({"jsonrpc": "2.0", "id": 9, "result": {}}))
            .await;
        let pong = client.request(json!(7), "ping", json!({})).await;
        assert_eq!(pong, json!({"jsonrpc": "2.0", "id": 7, "result": {}}));
    })
    .await;
    served.unwrap();
    assert!(commands.is_empty());
}

#[tokio::test]
async fn a_silent_endpoint_gets_each_request_answered_at_its_deadline() {
    let timing = Timing {
        keepalive: Duration::from_millis(20),
        list: Duration::from_millis(100),
        call: Duration::from_millis(200),
    };
    let (served, commands) = timed_session(silent_endpoint, timing, |mut client| async move {
        let listed = client.request(json!(1), "tools/list", json!({})).await;
        assert_eq!(
            listed,
            json!({"jsonrpc": "2.0", "id": 1, "error": {
                "code": INTERNAL_ERROR, "message": LIST_TIMED_OUT,
            }})
        );
        let params = json!({"name": "navigate", "arguments": {}});
        let called = client.request(json!(2), "tools/call", params).await;
        assert_eq!(
            called,
            json!({"jsonrpc": "2.0", "id": 2, "result": {
                "content": [{"type": "text", "text": CALL_TIMED_OUT}],
                "isError": true,
            }})
        );
    })
    .await;
    served.unwrap();
    assert!(methods(&commands).contains(&"Browser.getVersion"));
}

#[tokio::test]
async fn tools_list_passes_cursors_both_ways() {
    let (served, commands) = session(paged_endpoint, KEEPALIVE, |mut client| async move {
        let first = client.request(json!(1), "tools/list", json!({})).await;
        assert_eq!(
            first["result"],
            json!({"tools": tools(), "nextCursor": "page-2"})
        );
        let page = json!({"cursor": "page-2"});
        let second = client.request(json!(2), "tools/list", page).await;
        assert_eq!(second["result"], json!({"tools": []}));
    })
    .await;
    served.unwrap();
    assert_eq!(commands[0]["params"], json!({}));
    assert_eq!(commands[1]["params"], json!({"cursor": "page-2"}));
}

#[tokio::test]
async fn a_listing_without_a_tool_list_is_an_error() {
    let (served, _) = session(listless_endpoint, KEEPALIVE, |mut client| async move {
        let listed = client.request(json!(1), "tools/list", json!({})).await;
        assert_eq!(
            listed["error"],
            json!({"code": INTERNAL_ERROR, "message": NO_TOOL_LIST})
        );
    })
    .await;
    served.unwrap();
}

#[tokio::test]
async fn a_lost_connection_answers_pending_requests_and_ends_the_bridge() {
    let (served, commands) = session(dropping_endpoint, KEEPALIVE, |mut client| async move {
        let params = json!({"name": "navigate", "arguments": {}});
        let called = client.request(json!(1), "tools/call", params).await;
        assert_eq!(
            called,
            json!({"jsonrpc": "2.0", "id": 1, "error": {
                "code": INTERNAL_ERROR, "message": CONNECTION_LOST,
            }})
        );
        assert_eq!(client.next().await, None);
    })
    .await;
    assert!(served.is_err());
    assert_eq!(methods(&commands), ["Kitesurf.callTool"]);
}

#[tokio::test]
async fn an_idle_bridge_keeps_the_connection_alive() {
    let keepalive = Duration::from_millis(50);
    let (served, commands) = session(dropping_endpoint, keepalive, |mut client| async move {
        assert_eq!(client.next().await, None);
    })
    .await;
    assert!(served.is_err());
    assert_eq!(methods(&commands), ["Browser.getVersion"]);
}

#[tokio::test]
async fn a_tab_the_endpoint_opens_is_watched_and_its_tools_follow_the_endpoints() {
    let (served, commands) = session(pages_endpoint, KEEPALIVE, |mut client| async move {
        client.start().await;
        client.open(1, SHOP).await;
        client.quiet().await;
        let first = client.request(json!(2), "tools/list", json!({})).await;
        let paged = json!({"tools": first_tools(), "nextCursor": "more"});
        assert_eq!(first["result"], paged);
        let last = client.last_page(3).await;
        assert_eq!(
            names(&last),
            [
                "reload",
                "close",
                "page_book",
                "page_pay",
                "page_search_2",
                "page_track"
            ]
        );
        assert_eq!(
            last[4],
            json!({
                "name": "page_search_2",
                "description": format!(
                    "Provided by the page at {SHOP}, not by Kitesurf. Searches the catalog."
                ),
                "inputSchema": {"type": "object", "properties": {"query": {}}},
                "annotations": {"readOnlyHint": true},
            })
        );
        assert_eq!(
            last[2]["inputSchema"],
            json!({"type": "object", "properties": {}})
        );
    })
    .await;
    served.unwrap();
    assert_eq!(
        methods(&commands),
        [
            "Kitesurf.listTools",
            "Kitesurf.callTool",
            "WebMCP.enable",
            "Kitesurf.listTools",
            "Kitesurf.listTools"
        ]
    );
    assert_eq!(commands[2]["sessionId"], "shop.example");
}

#[tokio::test]
async fn a_page_that_keeps_changing_its_tools_is_announced_while_it_does() {
    let (served, _) = session(pages_endpoint, KEEPALIVE, |mut client| async move {
        client.start().await;
        client.open(1, SHOP).await;
        let params = json!({"name": "render", "arguments": {"url": SHOP}});
        let request = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": params});
        client.send(request).await;
        assert_eq!(client.reply().await, list_changed());
        let mut rendered = client.reply().await;
        while rendered == list_changed() {
            rendered = client.reply().await;
        }
        assert_eq!(rendered["id"], 2, "{rendered}");
    })
    .await;
    served.unwrap();
}

#[tokio::test]
async fn a_page_tool_runs_on_its_tab_and_the_page_answers_it() {
    let (served, commands) = session(pages_endpoint, KEEPALIVE, |mut client| async move {
        client.start().await;
        client.open(1, SHOP).await;
        let found = client
            .call(2, "page_search_2", json!({"query": "wool"}))
            .await;
        let frame = frame_of("shop.example");
        let invoked = json!({"frameId": frame, "toolName": "search", "input": {"query": "wool"}});
        let text = invoked.to_string();
        assert_eq!(found, json!({"content": [{"type": "text", "text": text}]}));
        let booked = client.call(3, "page_book", json!({})).await;
        assert_eq!(booked, failed("No seats left."));
        let paid = client.call(4, "page_pay", json!({})).await;
        assert_eq!(paid, failed("The page's tool ended as Canceled."));
    })
    .await;
    served.unwrap();
    let invocations: Vec<&Value> = commands
        .iter()
        .filter(|command| command["method"] == "WebMCP.invokeTool")
        .collect();
    let invoked = invocations
        .iter()
        .map(|command| &command["params"]["toolName"]);
    assert_eq!(invoked.collect::<Vec<_>>(), ["search", "book", "pay"]);
    assert!(invocations
        .iter()
        .all(|command| command["sessionId"] == "shop.example"));
}

#[tokio::test]
async fn tools_leave_when_the_page_removes_them_or_its_tab_closes() {
    let (served, commands) = session(pages_endpoint, KEEPALIVE, |mut client| async move {
        client.start().await;
        client.open(1, SHOP).await;
        let early = client.call(20, "page_later", json!({})).await;
        let asked = json!({"name": "page_later", "arguments": {}});
        assert_eq!(early, called_result(&asked));
        client.call(2, "reload", json!({"url": SHOP})).await;
        assert_eq!(client.reply().await, list_changed());
        let reloaded = client.last_page(3).await;
        assert_eq!(
            names(&reloaded),
            ["reload", "close", "page_book", "page_pay", "page_track"]
        );
        client.call(4, "close", json!({"url": SHOP})).await;
        assert_eq!(client.reply().await, list_changed());
        assert_eq!(names(&client.last_page(5).await), ["reload", "close"]);
        for (id, name) in [(6, "page_book"), (7, "page_search_2")] {
            let gone = client.call(id, name, json!({})).await;
            assert_eq!(gone, failed(&page_tool_gone(name)));
        }
    })
    .await;
    served.unwrap();
    let calls = commands
        .iter()
        .filter(|command| command["method"] == "Kitesurf.callTool");
    assert_eq!(calls.count(), 4);
    assert!(!methods(&commands).contains(&"WebMCP.invokeTool"));
}

#[tokio::test]
async fn tools_of_one_name_on_two_tabs_keep_names_of_their_own() {
    let (served, commands) = session(pages_endpoint, KEEPALIVE, |mut client| async move {
        client.start().await;
        client.open(1, SHOP).await;
        client.open(2, MALL).await;
        let both = client.last_page(3).await;
        let page = [
            "page_book",
            "page_book_2",
            "page_pay",
            "page_pay_2",
            "page_search_2",
            "page_search_3",
            "page_track",
            "page_track_2",
        ];
        assert_eq!(names(&both)[2..], page);
        let description = both[7]["description"].as_str().unwrap();
        assert!(description.starts_with(&format!("Provided by the page at {MALL}")));

        let found = client.call(4, "page_search_3", json!({})).await;
        let frame = frame_of("mall.example");
        let invoked = json!({"frameId": frame, "toolName": "search", "input": {}});
        assert_eq!(found["content"][0]["text"], invoked.to_string());
        let endpoints = client.call(5, "page_search", json!({})).await;
        let called = json!({"name": "page_search", "arguments": {}});
        assert_eq!(endpoints, called_result(&called));

        client.call(6, "close", json!({"url": SHOP})).await;
        assert_eq!(client.reply().await, list_changed());
        let left = client.last_page(7).await;
        let mall = ["page_book_2", "page_pay_2", "page_search_3", "page_track_2"];
        assert_eq!(names(&left)[2..], mall);
    })
    .await;
    served.unwrap();
    let invoked = commands
        .iter()
        .find(|command| command["method"] == "WebMCP.invokeTool")
        .unwrap();
    assert_eq!(invoked["sessionId"], "mall.example");
}

#[tokio::test]
async fn a_page_tool_the_page_never_answers_ends_at_the_call_deadline() {
    let timing = Timing {
        call: Duration::from_millis(300),
        ..TIMING
    };
    let (served, _) = timed_session(pages_endpoint, timing, |mut client| async move {
        client.start().await;
        client.open(1, SHOP).await;
        let started = Instant::now();
        let tracked = client.call(2, "page_track", json!({})).await;
        assert_eq!(tracked, failed(CALL_TIMED_OUT));
        assert!(started.elapsed() >= timing.call);
    })
    .await;
    served.unwrap();
}

#[tokio::test]
async fn a_lost_connection_answers_a_page_tool_still_running() {
    let (served, _) = session(pages_endpoint, KEEPALIVE, |mut client| async move {
        client.start().await;
        client.open(1, SHOP).await;
        let track = json!({"name": "page_track", "arguments": {}});
        let call = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": track});
        client.send(call).await;
        // The endpoint answers in order, so once this listing is back the page holds the
        // invocation and only the bridge's lost-connection path can answer it.
        let listed = client.request(json!(3), "tools/list", json!({})).await;
        assert_eq!(listed["id"], 3);
        let drop = json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {
            "name": "drop",
        }});
        client.send(drop).await;
        let mut lost = Vec::new();
        for _ in 0..2 {
            let reply = client.reply().await;
            let error = json!({"code": INTERNAL_ERROR, "message": CONNECTION_LOST});
            assert_eq!(reply["error"], error);
            lost.push(reply["id"].as_u64().unwrap());
        }
        lost.sort_unstable();
        assert_eq!(lost, [2, 4]);
        assert_eq!(client.next().await, None);
    })
    .await;
    assert!(served.is_err());
}

#[tokio::test]
async fn an_endpoint_without_webmcp_serves_only_its_own_tools() {
    let (served, commands) = session(webmcp_less_endpoint, KEEPALIVE, |mut client| async move {
        client.start().await;
        let opened = client.call(1, "navigate", json!({"url": SHOP})).await;
        assert_eq!(opened["isError"], false);
        client.quiet().await;
        assert_eq!(names(&client.last_page(2).await), ["reload", "close"]);
    })
    .await;
    served.unwrap();
    assert_eq!(
        methods(&commands),
        [
            "Kitesurf.listTools",
            "Kitesurf.callTool",
            "WebMCP.enable",
            "Kitesurf.listTools"
        ]
    );
}

const SECOND: &str = "abcdef0123456789abcdef0123456789";
const ACCESS: &str = "signed-in-access";
const LOGIN_DEADLINE: Duration = Duration::from_secs(300);

#[derive(Default)]
struct Fixture {
    accounts: Option<&'static [(&'static str, &'static str)]>,
    requested: Option<&'static str>,
    deadline: Option<Duration>,
    handshake: Option<Duration>,
    saved: bool,
}

struct SignedIn {
    served: Result<()>,
    saved: Option<String>,
    connected: Option<(String, String)>,
    oauth: Vec<String>,
    commands: Vec<Value>,
}

fn signed_in_tokens() -> String {
    let tokens = json!({
        "access_token": ACCESS, "token_type": "Bearer", "expires_in": 3600,
        "refresh_token": "signed-in-refresh",
    });
    tokens.to_string()
}

fn account_page(accounts: &[(&str, &str)]) -> String {
    let result: Vec<Value> = accounts
        .iter()
        .map(|(id, name)| json!({"id": id, "name": name}))
        .collect();
    json!({"success": true, "result": result, "result_info": {"total_pages": 1}}).to_string()
}

// Serves `script` as the client of a server whose saved login is missing, unless `saved` says it
// works; the fake OAuth endpoints list `accounts` once the test's browser brings the code.
async fn signing_in<F: Future<Output = ()>>(
    fixture: Fixture,
    script: impl FnOnce(Client, SocketAddr) -> F,
) -> SignedIn {
    let responses = fixture.accounts.map_or_else(Vec::new, |accounts| {
        vec![
            ("200 OK", signed_in_tokens()),
            ("200 OK", account_page(accounts)),
        ]
    });
    let deadline = fixture.deadline.unwrap_or(LOGIN_DEADLINE);
    let (mut oauth, oauth_server, callback) = mock_sign_in(responses, deadline).await;
    let (ws, endpoint) = endpoint(tools_endpoint).await;
    let (saved, ws) = if fixture.saved {
        (Ok(ws), None)
    } else {
        (Err(NoUsableLogin.into()), Some(ws))
    };
    let connected = RefCell::new(None);
    let login = Login {
        oauth: &mut oauth,
        account: fixture.requested.map(str::to_owned),
        handshake: fixture.handshake.unwrap_or(TEST_TIMEOUT),
        ask_again: Duration::from_millis(20),
        connect: |account, token| {
            *connected.borrow_mut() = Some((account, token));
            async move { ws.ok_or_else(|| "the saved login is connected already".into()) }
        },
    };
    let (input, server_input) = tokio::io::duplex(1 << 16);
    let (server_output, output) = tokio::io::duplex(1 << 16);
    let client = Client {
        input,
        output: BufReader::new(output).lines(),
        received: Vec::new(),
    };
    let lines = BufReader::new(server_input).lines();
    let served = serve(saved, Some(login), lines, server_output);
    let (served, ()) = tokio::time::timeout(TEST_TIMEOUT, async {
        tokio::join!(served, script(client, callback))
    })
    .await
    .expect("the session should end");
    SignedIn {
        served,
        saved: saved_account(&oauth),
        connected: connected.into_inner(),
        oauth: oauth_server.await.unwrap(),
        commands: endpoint.await.unwrap(),
    }
}

fn initialize_params(version: &str, capabilities: Value) -> Value {
    let client = json!({"name": "test", "version": "1"});
    json!({"protocolVersion": version, "capabilities": capabilities, "clientInfo": client})
}

fn answered(request: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": request["id"], "result": result})
}

fn accept() -> Value {
    json!({"action": "accept"})
}

impl Client {
    async fn elicited(&mut self, elicitation: Value) -> Value {
        let params = initialize_params("2025-11-25", json!({"elicitation": elicitation}));
        let initialized = self.request(json!(0), "initialize", params).await;
        assert_eq!(initialized["result"]["instructions"], WAITING);
        let notification = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        self.send(notification).await;
        let elicited = self.reply().await;
        assert_eq!(elicited["method"], "elicitation/create", "{elicited}");
        elicited
    }

    // Plays the user's browser coming back from Cloudflare with a code, for the state that the
    // elicited URL carries.
    async fn authorize(&self, callback: SocketAddr, elicited: &Value) {
        let url = reqwest::Url::parse(elicited["params"]["url"].as_str().unwrap()).unwrap();
        let state = url.query_pairs().find(|(name, _)| name == "state");
        let state = state.unwrap().1;
        let redirect = format!("http://{callback}/oauth/callback?code=the-code&state={state}");
        let client = crate::tls::client_builder().build().unwrap();
        let response = client.get(redirect).send().await.unwrap();
        assert_eq!(response.status(), 200);
    }

    async fn completed(&mut self, elicited: &Value) {
        let id = &elicited["params"]["elicitationId"];
        let complete = json!({"jsonrpc": "2.0", "method": "notifications/elicitation/complete",
            "params": {"elicitationId": id}});
        assert_eq!(self.reply().await, complete);
    }

    async fn connected(&mut self) {
        assert_eq!(self.reply().await, list_changed());
    }
}

#[tokio::test]
async fn a_client_that_opens_links_signs_in_then_gets_the_endpoints_tools() {
    let fixture = Fixture {
        accounts: Some(&[(ACCOUNT, "Only")]),
        ..Fixture::default()
    };
    let signed = signing_in(fixture, |mut client, callback| async move {
        let capabilities = json!({"elicitation": {"url": {}, "form": {}}});
        let params = initialize_params("2025-11-25", capabilities);
        let initialized = client.request(json!(1), "initialize", params).await;
        assert_eq!(
            initialized["result"],
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {"tools": {"listChanged": true}},
                "serverInfo": {"name": "kitesurf", "version": env!("CARGO_PKG_VERSION")},
                "instructions": WAITING,
            })
        );
        client.quiet().await;
        let notification = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        client.send(notification).await;
        let elicited = client.reply().await;
        assert_eq!(elicited["id"], SIGN_IN_REQUEST);
        assert_eq!(elicited["method"], "elicitation/create");
        let params = &elicited["params"];
        assert_eq!(
            (&params["mode"], &params["message"]),
            (&json!("url"), &json!(SIGN_IN))
        );
        let id = params["elicitationId"].as_str().unwrap();
        assert!(!id.is_empty() && !params["url"].as_str().unwrap().contains(id));
        let url = reqwest::Url::parse(params["url"].as_str().unwrap()).unwrap();
        let mut query: Vec<String> = url.query_pairs().map(|(name, _)| name.into()).collect();
        query.sort();
        let expected = [
            "client_id",
            "code_challenge",
            "code_challenge_method",
            "redirect_uri",
            "response_type",
            "scope",
            "state",
        ];
        assert_eq!(query, expected);

        let listed = client.request(json!(2), "tools/list", json!({})).await;
        assert_eq!(listed["result"], json!({"tools": []}));
        let call = json!({"name": "navigate", "arguments": {}});
        let called = client.request(json!(3), "tools/call", call).await;
        assert_eq!(called["result"], failed(SIGN_IN_FIRST));
        let pong = client
            .request(json!(SIGN_IN_REQUEST), "ping", json!({}))
            .await;
        assert_eq!(
            pong,
            json!({"jsonrpc": "2.0", "id": SIGN_IN_REQUEST, "result": {}})
        );
        client.send(answered(&elicited, accept())).await;
        let listed = client.request(json!(4), "tools/list", json!({})).await;
        assert_eq!(listed["result"], json!({"tools": []}));

        client.authorize(callback, &elicited).await;
        client.completed(&elicited).await;
        client.connected().await;
        let listed = client.request(json!(5), "tools/list", json!({})).await;
        assert_eq!(listed["result"], json!({"tools": tools()}));
        let leaked = client
            .received
            .iter()
            .find(|line| line.contains("signed-in-"));
        assert_eq!(leaked, None);
    })
    .await;
    signed.served.unwrap();
    assert_eq!(signed.saved.as_deref(), Some(ACCOUNT));
    assert_eq!(
        signed.connected,
        Some((ACCOUNT.to_owned(), ACCESS.to_owned()))
    );
    let exchange = form(&signed.oauth[0]);
    assert_eq!(exchange["code"], "the-code");
    assert_eq!(
        exchange["redirect_uri"],
        "http://localhost:8976/oauth/callback"
    );
    assert!(signed.oauth[1].starts_with("GET /accounts?"));
    assert_eq!(methods(&signed.commands), ["Kitesurf.listTools"]);
}

#[tokio::test]
async fn the_code_is_exchanged_with_the_verifier_behind_the_elicited_challenge() {
    let fixture = Fixture {
        accounts: Some(&[(ACCOUNT, "Only")]),
        ..Fixture::default()
    };
    let challenge = RefCell::new(String::new());
    let elicited_challenge = &challenge;
    let signed = signing_in(fixture, |mut client, callback| async move {
        let elicited = client.elicited(json!({"url": {}})).await;
        let url = reqwest::Url::parse(elicited["params"]["url"].as_str().unwrap()).unwrap();
        let sent = url.query_pairs().find(|(name, _)| name == "code_challenge");
        *elicited_challenge.borrow_mut() = sent.unwrap().1.into_owned();
        client.authorize(callback, &elicited).await;
        client.completed(&elicited).await;
        client.connected().await;
    })
    .await;
    signed.served.unwrap();
    let verifier = form(&signed.oauth[0])["code_verifier"].clone();
    let digest = <sha2::Sha256 as sha2::Digest>::digest(verifier.as_bytes());
    let derived = base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, digest);
    assert_eq!(derived, challenge.into_inner());
}

#[tokio::test]
async fn a_declined_or_refused_sign_in_ends_the_server() {
    let error = json!({"code": -32602, "message": "url mode is not allowed here"});
    for answer in [
        json!({"result": {"action": "decline"}}),
        json!({"error": error}),
    ] {
        let signed = signing_in(Fixture::default(), |mut client, _| async move {
            let elicited = client.elicited(json!({"url": {}})).await;
            let mut reply = answer;
            reply["jsonrpc"] = "2.0".into();
            reply["id"] = elicited["id"].clone();
            client.send(reply).await;
            assert_eq!(client.next().await, None);
        })
        .await;
        assert_eq!(signed.served.unwrap_err().to_string(), DECLINED);
        assert_eq!(signed.saved, None);
        assert!(signed.commands.is_empty());
    }
}

#[tokio::test]
async fn a_client_on_an_older_version_that_opens_links_is_asked_all_the_same() {
    let signed = signing_in(Fixture::default(), |mut client, _| async move {
        let capabilities = json!({"elicitation": {"url": {}, "form": {}}});
        let params = initialize_params("2025-06-18", capabilities);
        let initialized = client.request(json!(1), "initialize", params).await;
        assert_eq!(initialized["result"]["protocolVersion"], "2025-06-18");
        let notification = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        client.send(notification).await;
        let elicited = client.reply().await;
        assert_eq!(elicited["method"], "elicitation/create");
        assert_eq!(elicited["params"]["mode"], "url");
        let declined = answered(&elicited, json!({"action": "decline"}));
        client.send(declined).await;
        assert_eq!(client.next().await, None);
    })
    .await;
    assert_eq!(signed.served.unwrap_err().to_string(), DECLINED);
}

fn cancelled(request: &Value) -> Value {
    answered(request, json!({"action": "cancel"}))
}

#[tokio::test]
async fn a_cancel_that_comes_back_at_once_is_asked_again() {
    let fixture = Fixture {
        accounts: Some(&[(ACCOUNT, "Only")]),
        ..Fixture::default()
    };
    let signed = signing_in(fixture, |mut client, callback| async move {
        let elicited = client.elicited(json!({"url": {}})).await;
        client.send(cancelled(&elicited)).await;
        let again = client.reply().await;
        assert_eq!(again["id"], format!("{SIGN_IN_REQUEST}-2"));
        assert_eq!(again["params"], elicited["params"]);
        client.authorize(callback, &again).await;
        client.completed(&elicited).await;
        client.connected().await;
    })
    .await;
    signed.served.unwrap();
    assert_eq!(signed.saved.as_deref(), Some(ACCOUNT));
}

#[tokio::test]
async fn a_client_that_keeps_cancelling_ends_the_server_after_three_requests() {
    let signed = signing_in(Fixture::default(), |mut client, _| async move {
        let mut request = client.elicited(json!({"url": {}})).await;
        for expected in ["kitesurf-sign-in-2", "kitesurf-sign-in-3"] {
            client.send(cancelled(&request)).await;
            request = client.reply().await;
            assert_eq!(request["id"], expected);
        }
        client.send(cancelled(&request)).await;
        assert_eq!(client.next().await, None);
    })
    .await;
    assert_eq!(signed.served.unwrap_err().to_string(), DECLINED);
}

#[tokio::test]
async fn a_cancel_someone_had_time_to_choose_ends_the_server() {
    let signed = signing_in(Fixture::default(), |mut client, _| async move {
        let elicited = client.elicited(json!({"url": {}})).await;
        tokio::time::sleep(Duration::from_millis(1100)).await;
        client.send(cancelled(&elicited)).await;
        assert_eq!(client.next().await, None);
    })
    .await;
    assert_eq!(signed.served.unwrap_err().to_string(), DECLINED);
}

#[tokio::test]
async fn a_client_that_stalls_in_the_handshake_ends_the_server() {
    let guidance = NoUsableLogin.to_string();
    for initializes in [false, true] {
        let fixture = Fixture {
            handshake: Some(Duration::from_millis(200)),
            ..Fixture::default()
        };
        let signed = signing_in(fixture, |mut client, _| async move {
            if initializes {
                let capabilities = json!({"elicitation": {"url": {}}});
                let params = initialize_params("2025-11-25", capabilities);
                let initialized = client.request(json!(1), "initialize", params).await;
                assert_eq!(initialized["result"]["instructions"], WAITING);
            }
            assert_eq!(client.next().await, None);
        })
        .await;
        assert_eq!(signed.served.unwrap_err().to_string(), guidance);
    }
}

#[tokio::test]
async fn a_sign_in_nobody_finishes_ends_at_the_login_deadline() {
    let fixture = Fixture {
        deadline: Some(Duration::from_millis(300)),
        ..Fixture::default()
    };
    let signed = signing_in(fixture, |mut client, _| async move {
        let elicited = client.elicited(json!({"url": {}})).await;
        let started = Instant::now();
        client.send(answered(&elicited, accept())).await;
        assert_eq!(client.next().await, None);
        assert!(started.elapsed() >= Duration::from_millis(250));
    })
    .await;
    assert_eq!(signed.served.unwrap_err().to_string(), TIMED_OUT);
    assert_eq!(signed.saved, None);
}

#[tokio::test]
async fn a_client_that_cannot_open_links_gets_the_sign_in_guidance() {
    let guidance = NoUsableLogin.to_string();
    for (version, capabilities) in [
        ("2025-11-25", json!({})),
        ("2025-11-25", json!({"elicitation": {}})),
        ("2025-11-25", json!({"elicitation": {"form": {}}})),
        ("2025-06-18", json!({"elicitation": {"form": {}}})),
    ] {
        let message = guidance.clone();
        let signed = signing_in(Fixture::default(), |mut client, _| async move {
            let params = initialize_params(version, capabilities);
            let refused = client.request(json!(1), "initialize", params).await;
            let error = json!({"code": INTERNAL_ERROR, "message": message});
            assert_eq!(refused, json!({"jsonrpc": "2.0", "id": 1, "error": error}));
            assert_eq!(client.next().await, None);
        })
        .await;
        assert_eq!(signed.served.unwrap_err().to_string(), guidance);
    }
    let signed = signing_in(Fixture::default(), |client, _| async move {
        drop(client);
    })
    .await;
    assert_eq!(signed.served.unwrap_err().to_string(), guidance);
}

#[tokio::test]
async fn several_accounts_are_offered_in_a_form_and_only_an_offered_one_is_taken() {
    let accounts: &[(&str, &str)] = &[(ACCOUNT, "First"), (SECOND, "Second")];
    let offered = "00000000000000000000000000000000";
    for (answer, saved) in [
        (
            json!({"action": "accept", "content": {"account": SECOND}}),
            Some(SECOND),
        ),
        (
            json!({"action": "accept", "content": {"account": offered}}),
            None,
        ),
        (json!({"action": "decline"}), None),
    ] {
        let fixture = Fixture {
            accounts: Some(accounts),
            ..Fixture::default()
        };
        let signed = signing_in(fixture, |mut client, callback| async move {
            let elicited = client.elicited(json!({"url": {}, "form": {}})).await;
            client.authorize(callback, &elicited).await;
            client.completed(&elicited).await;
            let form = client.reply().await;
            assert_eq!(form["id"], ACCOUNT_REQUEST);
            let choices =
                json!([{"const": ACCOUNT, "title": "First"}, {"const": SECOND, "title": "Second"}]);
            let account =
                json!({"type": "string", "title": "Cloudflare account", "oneOf": choices});
            assert_eq!(
                form["params"],
                json!({"mode": "form", "message": CHOOSE, "requestedSchema": {
                    "type": "object", "properties": {"account": account}, "required": ["account"],
                }})
            );
            client.send(answered(&form, answer)).await;
            if saved.is_some() {
                client.connected().await;
            } else {
                assert_eq!(client.next().await, None);
            }
        })
        .await;
        assert_eq!(signed.saved.as_deref(), saved);
        match saved {
            Some(account) => assert_eq!(signed.connected.unwrap().0, account),
            None => assert_eq!(signed.served.unwrap_err().to_string(), NO_ACCOUNT),
        }
    }
}

#[tokio::test]
async fn several_accounts_without_forms_need_cloudflare_account_id() {
    let fixture = Fixture {
        accounts: Some(&[(ACCOUNT, "First"), (SECOND, "Second")]),
        ..Fixture::default()
    };
    let signed = signing_in(fixture, |mut client, callback| async move {
        let elicited = client.elicited(json!({"url": {}})).await;
        client.authorize(callback, &elicited).await;
        client.completed(&elicited).await;
        assert_eq!(client.next().await, None);
    })
    .await;
    assert_eq!(signed.served.unwrap_err().to_string(), NO_ACCOUNT);
    assert_eq!(signed.saved, None);

    let fixture = Fixture {
        accounts: Some(&[(ACCOUNT, "First"), (SECOND, "Second")]),
        requested: Some(SECOND),
        ..Fixture::default()
    };
    let signed = signing_in(fixture, |mut client, callback| async move {
        let elicited = client.elicited(json!({"url": {}, "form": {}})).await;
        client.authorize(callback, &elicited).await;
        client.completed(&elicited).await;
        client.connected().await;
    })
    .await;
    signed.served.unwrap();
    assert_eq!(signed.saved.as_deref(), Some(SECOND));
}

#[tokio::test]
async fn a_working_saved_login_is_used_without_asking() {
    let fixture = Fixture {
        saved: true,
        ..Fixture::default()
    };
    let signed = signing_in(fixture, |mut client, _| async move {
        let capabilities = json!({"elicitation": {"url": {}, "form": {}}});
        let params = initialize_params("2025-11-25", capabilities);
        let initialized = client.request(json!(1), "initialize", params).await;
        assert_eq!(initialized["result"]["instructions"], INSTRUCTIONS);
        let notification = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        client.send(notification).await;
        client.quiet().await;
        let listed = client.request(json!(2), "tools/list", json!({})).await;
        assert_eq!(listed["result"], json!({"tools": tools()}));
    })
    .await;
    signed.served.unwrap();
    assert_eq!((signed.saved, signed.connected), (None, None));
    assert_eq!(methods(&signed.commands), ["Kitesurf.listTools"; 2]);
}
