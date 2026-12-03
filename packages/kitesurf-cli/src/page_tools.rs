// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The tools pages register through WebMCP, as the engine's `WebMCP` CDP domain reports them for
//! the tabs on this connection, mapped to MCP tools an MCP client can list and call.

use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

// A page chooses its tools' names, so the prefix tells a model which tools are the page's and
// keeps them apart from the endpoint's, unless one of those starts with it too.
const PREFIX: &str = "page_";
const MAX_NAME: usize = 64;

struct PageTool {
    session: String,
    frame: String,
    name: String,
    description: String,
    input_schema: Value,
    read_only: bool,
}

// `Watch` hands back a newly attached tab's session: only the connection's owner can send the
// command that starts the WebMCP watch on it.
pub enum Effect {
    None,
    Watch(String),
    Changed,
}

pub enum Route {
    Endpoint,
    Page(String, Value),
    Gone,
}

#[derive(Default)]
pub struct PageTools {
    tools: BTreeMap<String, PageTool>,
    urls: HashMap<String, String>,
    endpoint: HashSet<String>,
}

impl PageTools {
    pub fn event(&mut self, event: &Value) -> Effect {
        let params = &event["params"];
        let session = event["sessionId"].as_str();
        match (event["method"].as_str(), session) {
            (Some("Target.attachedToTarget"), _) if params["targetInfo"]["type"] == "page" => {
                match params["sessionId"].as_str() {
                    Some(attached) => Effect::Watch(attached.to_owned()),
                    None => Effect::None,
                }
            }
            (Some("Target.detachedFromTarget"), _) => {
                let detached = params["sessionId"].as_str().unwrap_or_default();
                self.urls.remove(detached);
                self.retain(|tool| tool.session != detached)
            }
            (Some("Page.frameNavigated"), Some(session))
                if params["frame"]["parentId"].is_null() =>
            {
                let url = params["frame"]["url"].as_str().unwrap_or_default();
                self.urls.insert(session.to_owned(), url.to_owned());
                Effect::None
            }
            (Some("WebMCP.toolsAdded"), Some(session)) => self.added(session, &params["tools"]),
            (Some("WebMCP.toolsRemoved"), Some(session)) => {
                let removed: Vec<&str> = names(&params["tools"]).collect();
                self.retain(|tool| {
                    tool.session != session || !removed.contains(&tool.name.as_str())
                })
            }
            _ => Effect::None,
        }
    }

    fn added(&mut self, session: &str, tools: &Value) -> Effect {
        let mut changed = false;
        for tool in tools.as_array().into_iter().flatten() {
            let (Some(name), Some(frame)) = (tool["name"].as_str(), tool["frameId"].as_str())
            else {
                continue;
            };
            let schema = &tool["inputSchema"];
            let added = PageTool {
                session: session.to_owned(),
                frame: frame.to_owned(),
                name: name.to_owned(),
                description: tool["description"].as_str().unwrap_or_default().to_owned(),
                input_schema: if schema.is_object() {
                    schema.clone()
                } else {
                    json!({"type": "object", "properties": {}})
                },
                read_only: tool["annotations"]["readOnly"] == true,
            };
            let named = self.name_for(session, name);
            self.tools.insert(named, added);
            changed = true;
        }
        if changed {
            Effect::Changed
        } else {
            Effect::None
        }
    }

    // Two tabs can register one name, and a page's can be an endpoint tool's: numbering the later
    // one keeps every name unique, and a tool keeps its name for as long as it exists.
    fn name_for(&self, session: &str, name: &str) -> String {
        let mut tools = self.tools.iter();
        if let Some((named, _)) =
            tools.find(|(_, tool)| tool.session == session && tool.name == name)
        {
            return named.clone();
        }
        let safe: String = name
            .chars()
            .map(|c| match c {
                'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '-' => c,
                _ => '_',
            })
            .collect();
        let taken =
            |named: &String| self.tools.contains_key(named) || self.endpoint.contains(named);
        (1..)
            .map(|n| numbered(&safe, n))
            .find(|named| !taken(named))
            .expect("only finitely many names are taken")
    }

    // An endpoint tool wins over a page tool of its name. A page tool named before a later page of
    // the endpoint's listing showed that name is hidden, not renamed, so no name ever changes.
    pub fn endpoint_tools(&mut self, tools: &Value) {
        self.endpoint.extend(names(tools).map(str::to_owned));
    }

    fn retain(&mut self, keep: impl Fn(&PageTool) -> bool) -> Effect {
        let before = self.tools.len();
        self.tools.retain(|_, tool| keep(tool));
        if self.tools.len() == before {
            Effect::None
        } else {
            Effect::Changed
        }
    }

    pub fn listing(&self) -> Vec<Value> {
        self.tools
            .iter()
            .filter(|(name, _)| !self.endpoint.contains(*name))
            .map(|(name, tool)| {
                let page = match self.urls.get(&tool.session) {
                    Some(url) if !url.is_empty() => format!("the page at {url}"),
                    _ => "the open page".to_owned(),
                };
                json!({
                    "name": name,
                    "description": format!(
                        "Provided by {page}, not by Kitesurf. {}",
                        tool.description
                    ),
                    "inputSchema": tool.input_schema,
                    "annotations": {"readOnlyHint": tool.read_only},
                })
            })
            .collect()
    }

    pub fn route(&self, name: &str, arguments: &Value) -> Route {
        if self.endpoint.contains(name) {
            return Route::Endpoint;
        }
        match self.tools.get(name) {
            Some(tool) => {
                let params =
                    json!({"frameId": tool.frame, "toolName": tool.name, "input": arguments});
                Route::Page(tool.session.clone(), params)
            }
            None if name.starts_with(PREFIX) => Route::Gone,
            None => Route::Endpoint,
        }
    }
}

fn names(tools: &Value) -> impl Iterator<Item = &str> {
    let tools = tools.as_array().into_iter().flatten();
    tools.filter_map(|tool| tool["name"].as_str())
}

fn numbered(safe: &str, n: usize) -> String {
    let suffix = if n == 1 {
        String::new()
    } else {
        format!("_{n}")
    };
    let room = MAX_NAME - PREFIX.len() - suffix.len();
    format!("{PREFIX}{}{suffix}", &safe[..safe.len().min(room)])
}

// A tool that returns MCP content passes through unchanged. Any other value becomes one text
// block, so the raw output of a declarative form still reaches the model.
pub fn result(responded: &Value) -> Value {
    let failed =
        |text: String| json!({"content": [{"type": "text", "text": text}], "isError": true});
    let output = &responded["output"];
    match responded["status"].as_str() {
        Some("Completed") if output["content"].is_array() => output.clone(),
        Some("Completed") => {
            let text = match output {
                Value::String(text) => text.clone(),
                Value::Null => "The page's tool returned nothing.".to_owned(),
                other => other.to_string(),
            };
            json!({"content": [{"type": "text", "text": text}]})
        }
        status => failed(responded["errorText"].as_str().map_or_else(
            || format!("The page's tool ended as {}.", status.unwrap_or("unknown")),
            str::to_owned,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn added(session: &str, name: &str) -> Value {
        json!({"method": "WebMCP.toolsAdded", "sessionId": session, "params": {"tools": [{
            "name": name, "description": "Searches the catalog.", "frameId": "F1",
            "inputSchema": {"type": "object", "properties": {"query": {"type": "string"}}},
            "annotations": {"readOnly": true},
        }]}})
    }

    #[test]
    fn a_tab_is_watched_and_its_tools_are_listed_under_the_page_prefix() {
        let mut pages = PageTools::default();
        let attached = json!({"method": "Target.attachedToTarget", "params": {
            "sessionId": "S1", "targetInfo": {"type": "page"},
        }});
        assert!(matches!(pages.event(&attached), Effect::Watch(session) if session == "S1"));
        let navigated = json!({"method": "Page.frameNavigated", "sessionId": "S1", "params": {
            "frame": {"url": "https://shop.example/"},
        }});
        assert!(matches!(pages.event(&navigated), Effect::None));
        assert!(matches!(
            pages.event(&added("S1", "search")),
            Effect::Changed
        ));

        assert_eq!(
            pages.listing(),
            [json!({
                "name": "page_search",
                "description": "Provided by the page at https://shop.example/, not by Kitesurf. Searches the catalog.",
                "inputSchema": {"type": "object", "properties": {"query": {"type": "string"}}},
                "annotations": {"readOnlyHint": true},
            })]
        );
        let Route::Page(session, params) = pages.route("page_search", &json!({"query": "wool"}))
        else {
            panic!("page_search should be the page's");
        };
        assert_eq!(session, "S1");
        assert_eq!(
            params,
            json!({"frameId": "F1", "toolName": "search", "input": {"query": "wool"}})
        );
        assert!(matches!(pages.route("search", &json!({})), Route::Endpoint));
        assert!(matches!(pages.route("page_book", &json!({})), Route::Gone));
    }

    fn listed(pages: &PageTools) -> Vec<String> {
        let listing = pages.listing();
        let names = listing.iter().map(|tool| tool["name"].as_str().unwrap());
        names.map(str::to_owned).collect()
    }

    #[test]
    fn names_stay_unique_short_and_stable_and_yield_to_the_endpoints() {
        let mut pages = PageTools::default();
        pages.endpoint_tools(&json!([{"name": "navigate"}, {"name": "page_search"}]));
        let long = "x".repeat(70);
        for (session, name) in [
            ("S1", "search"),
            ("S2", "search"),
            ("S1", "a.b"),
            ("S1", "a b"),
            ("S1", long.as_str()),
            ("S2", long.as_str()),
            ("S1", "search"),
        ] {
            pages.event(&added(session, name));
        }
        let x = |end: &str| format!("page_{}{end}", "x".repeat(59 - end.len()));
        let short = ["page_a_b", "page_a_b_2", "page_search_2", "page_search_3"];
        let mut expected: Vec<String> = short.map(str::to_owned).to_vec();
        expected.extend([x(""), x("_2")]);
        expected.sort();
        assert_eq!(listed(&pages), expected);
        assert!(listed(&pages).iter().all(|name| name.len() <= MAX_NAME));
        assert!(matches!(
            pages.route("page_search", &json!({})),
            Route::Endpoint
        ));
        let routed = pages.route("page_search_3", &json!({}));
        assert!(matches!(routed, Route::Page(session, _) if session == "S2"));

        let detached =
            json!({"method": "Target.detachedFromTarget", "params": {"sessionId": "S1"}});
        pages.event(&detached);
        pages.event(&added("S3", "search"));
        let mut expected = vec![
            "page_search_2".to_owned(),
            "page_search_3".to_owned(),
            x("_2"),
        ];
        expected.sort();
        assert_eq!(listed(&pages), expected);

        pages.endpoint_tools(&json!([{"name": "page_search_3"}]));
        assert!(!listed(&pages).contains(&"page_search_3".to_owned()));
        assert!(matches!(
            pages.route("page_search_3", &json!({})),
            Route::Endpoint
        ));
    }

    #[test]
    fn removed_tools_and_closed_tabs_leave_the_listing() {
        let mut pages = PageTools::default();
        pages.event(&added("S1", "search"));
        pages.event(&added("S2", "book"));
        let removed = json!({"method": "WebMCP.toolsRemoved", "sessionId": "S1", "params": {
            "tools": [{"name": "search", "frameId": "F1"}],
        }});
        assert!(matches!(pages.event(&removed), Effect::Changed));
        assert!(matches!(pages.event(&removed), Effect::None));
        let detached =
            json!({"method": "Target.detachedFromTarget", "params": {"sessionId": "S2"}});
        assert!(matches!(pages.event(&detached), Effect::Changed));
        assert!(pages.listing().is_empty());
    }

    #[test]
    fn a_tool_response_becomes_an_mcp_result() {
        let content = json!({"content": [{"type": "text", "text": "3 results"}]});
        let completed = json!({"invocationId": "i1", "status": "Completed", "output": content});
        assert_eq!(result(&completed), content);
        let raw = json!({"invocationId": "i2", "status": "Completed", "output": {"ok": true}});
        assert_eq!(
            result(&raw),
            json!({"content": [{"type": "text", "text": "{\"ok\":true}"}]})
        );
        let failed = json!({"invocationId": "i3", "status": "Error", "errorText": "tool threw"});
        assert_eq!(
            result(&failed),
            json!({"content": [{"type": "text", "text": "tool threw"}], "isError": true})
        );
        let canceled = json!({"invocationId": "i4", "status": "Canceled"});
        assert_eq!(
            result(&canceled)["content"][0]["text"],
            "The page's tool ended as Canceled."
        );
    }
}
