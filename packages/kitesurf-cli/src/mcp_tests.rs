// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use std::future::Future;
use tokio::io::{BufReader, DuplexStream, Lines};
use tokio::net::TcpListener;

const TEST_TIMEOUT: Duration = Duration::from_secs(10);
const INSTRUCTIONS: &str = "Open a page with navigate, then act on it with do.";

// `None` drops the connection without a reply. `Some(Value::Null)` keeps it open and never
// answers that command.
type Answer = fn(&str, &Value) -> Option<Value>;

fn tools() -> Value {
    json!([{
        "name": "navigate",
        "description": "Open a URL in a new tab.",
        "inputSchema": {"type": "object", "properties": {"url": {"type": "string"}}},
    }])
}

fn tools_endpoint(method: &str, params: &Value) -> Option<Value> {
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

fn bare_endpoint(method: &str, _: &Value) -> Option<Value> {
    Some(json!({"error": {"code": -32601, "message": format!("'{method}' wasn't found")}}))
}

fn failing_endpoint(_: &str, _: &Value) -> Option<Value> {
    Some(json!({"error": {"code": -32000, "message": "tool server unavailable"}}))
}

// Answers keepalives and nothing else, as an engine whose socket stays up after it has stopped
// serving its tools.
fn silent_endpoint(method: &str, _: &Value) -> Option<Value> {
    Some(match method {
        "Browser.getVersion" => json!({"result": {}}),
        _ => Value::Null,
    })
}

fn paged_endpoint(method: &str, params: &Value) -> Option<Value> {
    Some(match (method, params["cursor"].as_str()) {
        ("Kitesurf.listTools", None) => {
            json!({"result": {"tools": tools(), "nextCursor": "page-2"}})
        }
        ("Kitesurf.listTools", Some(_)) => json!({"result": {"tools": []}}),
        _ => json!({"result": {}}),
    })
}

fn listless_endpoint(_: &str, _: &Value) -> Option<Value> {
    Some(json!({"result": {"instructions": INSTRUCTIONS}}))
}

// Answers like `tools_endpoint` until it sees `method`, then drops the connection without a
// Close frame, as a restarted engine or a dropped network does.
fn dropping_endpoint(method: &str, params: &Value) -> Option<Value> {
    let drops = ["Kitesurf.callTool", "Browser.getVersion"];
    (!drops.contains(&method))
        .then(|| tools_endpoint(method, params))
        .flatten()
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
            let Some(mut reply) = answer(command["method"].as_str().unwrap(), &command["params"])
            else {
                break;
            };
            if reply.is_null() {
                continue;
            }
            reply["id"] = command["id"].clone();
            let event = json!({"method": "Target.targetInfoChanged", "params": {}});
            socket
                .send(Message::Text(event.to_string().into()))
                .await
                .unwrap();
            socket
                .send(Message::Text(reply.to_string().into()))
                .await
                .unwrap();
        }
        commands
    });
    let (ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    (ws, server)
}

struct Client {
    input: DuplexStream,
    output: Lines<BufReader<DuplexStream>>,
}

impl Client {
    async fn send(&mut self, message: Value) {
        let line = format!("{message}\n");
        self.input.write_all(line.as_bytes()).await.unwrap();
    }

    async fn next(&mut self) -> Option<Value> {
        let line = self.output.next_line().await.unwrap()?;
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
    };
    let served = bridge(&mut ws, BufReader::new(bridge_input), bridge_output, timing);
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
                "capabilities": {"tools": {}},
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
        assert_eq!(initialized["result"]["capabilities"], json!({"tools": {}}));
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
