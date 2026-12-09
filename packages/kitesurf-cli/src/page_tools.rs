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
// A page decides how many tools it registers and how long they are, and all of it becomes the
// client's context and this server's memory, so each is cut off at a size no honest page needs.
const MAX_TOOLS: usize = 256;
const MAX_RETIRED: usize = 1024;
const MAX_DESCRIPTION: usize = 1024;
const MAX_SCHEMA: usize = 16 * 1024;

struct PageTool {
    session: String,
    frame: String,
    name: String,
    scope: String,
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
    documents: HashMap<String, u64>,
    endpoint: HashSet<String>,
    endpoint_complete: bool,
    retired: HashMap<String, (String, String)>,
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
                self.documents.remove(detached);
                self.retain(|tool| tool.session != detached)
            }
            (Some("Page.frameNavigated"), Some(session))
                if params["frame"]["parentId"].is_null() =>
            {
                let url = params["frame"]["url"].as_str().unwrap_or_default();
                self.urls.insert(session.to_owned(), url.to_owned());
                *self.documents.entry(session.to_owned()).or_default() += 1;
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
            let Some(named) = self.name_for(session, name) else {
                continue;
            };
            let description = tool["description"].as_str().unwrap_or_default();
            let added = PageTool {
                session: session.to_owned(),
                frame: frame.to_owned(),
                name: name.to_owned(),
                scope: self.scope(session),
                description: description.chars().take(MAX_DESCRIPTION).collect(),
                input_schema: input_schema(&tool["inputSchema"]),
                read_only: tool["annotations"]["readOnly"] == true,
            };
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
    fn name_for(&self, session: &str, name: &str) -> Option<String> {
        let mut tools = self.tools.iter();
        if let Some((named, _)) =
            tools.find(|(_, tool)| tool.session == session && tool.name == name)
        {
            return Some(named.clone());
        }
        if self.tools.len() >= MAX_TOOLS {
            return None;
        }
        let safe: String = name
            .chars()
            .map(|c| match c {
                'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '-' => c,
                _ => '_',
            })
            .collect();
        // A freed name goes back only to the tool that had it: a client still holding the old
        // definition would otherwise send another page arguments meant for the first one.
        let owner = (self.scope(session), name.to_owned());
        let room = self.retired.len() < MAX_RETIRED;
        let free = |named: &String| match self.retired.get(named) {
            Some(first) => *first == owner,
            None => room,
        };
        let fits = |named: &String| {
            !self.tools.contains_key(named) && !self.endpoint.contains(named) && free(named)
        };
        let most = self.tools.len() + self.endpoint.len() + self.retired.len() + 1;
        (1..=most).map(|n| numbered(&safe, n)).find(fits)
    }

    // What a freed name stays bound to, with the tool's own name: the page's origin, or, for a
    // page without one, that one document in its tab, so that no later page there gets the name.
    fn scope(&self, session: &str) -> String {
        let url = self.urls.get(session);
        let origin = url.and_then(|url| reqwest::Url::parse(url).ok());
        match origin.map(|url| url.origin()) {
            Some(origin) if origin.is_tuple() => origin.ascii_serialization(),
            _ => {
                let document = self.documents.get(session).copied().unwrap_or_default();
                format!("tab {session} document {document}")
            }
        }
    }

    // An endpoint tool wins over a page tool of its name. A page tool named before a later page of
    // the endpoint's listing showed that name is hidden, not renamed, so no name ever changes.
    pub fn endpoint_tools(&mut self, tools: &Value, last_page: bool) {
        self.endpoint.extend(names(tools).map(str::to_owned));
        self.endpoint_complete |= last_page;
    }

    fn retain(&mut self, keep: impl Fn(&PageTool) -> bool) -> Effect {
        let tools = self.tools.iter();
        let gone: Vec<String> = tools
            .filter(|(_, tool)| !keep(tool))
            .map(|(named, _)| named.clone())
            .collect();
        for named in &gone {
            if let Some(tool) = self.tools.remove(named) {
                self.retired.insert(named.clone(), (tool.scope, tool.name));
            }
        }
        if gone.is_empty() {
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
            // Until the endpoint's whole listing is seen, a name with the prefix may be one of
            // its own tools on a page not fetched yet, and the endpoint must get to answer it.
            None if name.starts_with(PREFIX) && self.endpoint_complete => Route::Gone,
            None => Route::Endpoint,
        }
    }
}

// MCP requires an object schema, and a strict client drops the whole tool list over one tool
// without it; a page may register `{}` for a tool that takes nothing, or no schema at all.
fn input_schema(schema: &Value) -> Value {
    let untyped = |fields: &serde_json::Map<String, Value>| match fields.get("type") {
        None => true,
        Some(kind) => kind == "object",
    };
    match schema.as_object() {
        Some(fields) if untyped(fields) && schema.to_string().len() <= MAX_SCHEMA => {
            let mut schema = fields.clone();
            schema.insert("type".to_owned(), "object".into());
            Value::Object(schema)
        }
        _ => json!({"type": "object", "properties": {}}),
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
    let blocks = |content: &Value| {
        let items = content.as_array();
        items.is_some_and(|items| items.iter().all(|item| item["type"].is_string()))
    };
    match responded["status"].as_str() {
        Some("Completed") if blocks(&output["content"]) => output.clone(),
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

    fn navigated(session: &str, url: &str) -> Value {
        let frame = json!({"url": url});
        json!({"method": "Page.frameNavigated", "sessionId": session, "params": {"frame": frame}})
    }

    fn detached(session: &str) -> Value {
        json!({"method": "Target.detachedFromTarget", "params": {"sessionId": session}})
    }

    fn removed(session: &str, name: &str) -> Value {
        json!({"method": "WebMCP.toolsRemoved", "sessionId": session, "params": {
            "tools": [{"name": name, "frameId": "F1"}],
        }})
    }

    fn tool(session: &str, name: &str, description: &str, schema: Value) -> Value {
        json!({"method": "WebMCP.toolsAdded", "sessionId": session, "params": {"tools": [{
            "name": name, "description": description, "frameId": "F1", "inputSchema": schema,
        }]}})
    }

    #[test]
    fn a_tab_is_watched_and_its_tools_are_listed_under_the_page_prefix() {
        let mut pages = PageTools::default();
        let attached = json!({"method": "Target.attachedToTarget", "params": {
            "sessionId": "S1", "targetInfo": {"type": "page"},
        }});
        assert!(matches!(pages.event(&attached), Effect::Watch(session) if session == "S1"));
        let navigated = navigated("S1", "https://shop.example/");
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
    }

    #[test]
    fn an_unknown_prefixed_name_is_the_endpoints_until_its_listing_is_complete() {
        let mut pages = PageTools::default();
        pages.endpoint_tools(&json!([{"name": "navigate"}]), false);
        assert!(matches!(
            pages.route("page_book", &json!({})),
            Route::Endpoint
        ));
        pages.endpoint_tools(&json!([{"name": "page_reload"}]), true);
        assert!(matches!(pages.route("page_book", &json!({})), Route::Gone));
        assert!(matches!(
            pages.route("page_reload", &json!({})),
            Route::Endpoint
        ));
    }

    fn listed(pages: &PageTools) -> Vec<String> {
        let listing = pages.listing();
        let names = listing.iter().map(|tool| tool["name"].as_str().unwrap());
        names.map(str::to_owned).collect()
    }

    #[test]
    fn names_stay_unique_short_and_stable_and_yield_to_the_endpoints() {
        let mut pages = PageTools::default();
        pages.endpoint_tools(
            &json!([{"name": "navigate"}, {"name": "page_search"}]),
            false,
        );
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

        pages.event(&detached("S1"));
        pages.event(&added("S3", "search"));
        let mut expected = vec![
            "page_search_3".to_owned(),
            "page_search_4".to_owned(),
            x("_2"),
        ];
        expected.sort();
        assert_eq!(listed(&pages), expected);

        pages.endpoint_tools(&json!([{"name": "page_search_3"}]), true);
        assert!(!listed(&pages).contains(&"page_search_3".to_owned()));
        assert!(matches!(
            pages.route("page_search_3", &json!({})),
            Route::Endpoint
        ));
    }

    #[test]
    fn every_listed_schema_is_an_object_schema_whatever_the_page_registered() {
        let mut pages = PageTools::default();
        let schemas = [
            ("empty", json!({})),
            ("untyped", json!({"properties": {"q": {"type": "string"}}})),
            ("typed", json!({"type": "object", "required": ["q"]})),
            ("scalar", json!({"type": "string"})),
            ("missing", Value::Null),
        ];
        for (name, schema) in &schemas {
            let mut tool = json!({"name": name, "description": "", "frameId": "F1"});
            if !schema.is_null() {
                tool["inputSchema"] = schema.clone();
            }
            let event = json!({"method": "WebMCP.toolsAdded", "sessionId": "S1",
                "params": {"tools": [tool]}});
            pages.event(&event);
        }
        let listed: std::collections::HashMap<String, Value> = pages
            .listing()
            .into_iter()
            .map(|tool| {
                (
                    tool["name"].as_str().unwrap().to_owned(),
                    tool["inputSchema"].clone(),
                )
            })
            .collect();
        assert_eq!(listed["page_empty"], json!({"type": "object"}));
        assert_eq!(
            listed["page_untyped"],
            json!({"type": "object", "properties": {"q": {"type": "string"}}})
        );
        assert_eq!(
            listed["page_typed"],
            json!({"type": "object", "required": ["q"]})
        );
        assert_eq!(
            listed["page_scalar"],
            json!({"type": "object", "properties": {}})
        );
        assert_eq!(
            listed["page_missing"],
            json!({"type": "object", "properties": {}})
        );
    }

    #[test]
    fn removed_tools_and_closed_tabs_leave_the_listing() {
        let mut pages = PageTools::default();
        pages.event(&added("S1", "search"));
        pages.event(&added("S2", "book"));
        let removed = removed("S1", "search");
        assert!(matches!(pages.event(&removed), Effect::Changed));
        assert!(matches!(pages.event(&removed), Effect::None));
        assert!(matches!(pages.event(&detached("S2")), Effect::Changed));
        assert!(pages.listing().is_empty());
    }

    #[test]
    fn a_freed_name_goes_back_only_to_the_tool_that_had_it() {
        let mut pages = PageTools::default();
        pages.endpoint_tools(&json!([]), true);
        pages.event(&navigated("S1", "https://shop.example/cart"));
        pages.event(&added("S1", "search"));
        pages.event(&removed("S1", "search"));
        pages.event(&added("S1", "search"));
        assert_eq!(listed(&pages), ["page_search"]);

        pages.event(&detached("S1"));
        pages.event(&navigated("S2", "https://mall.example/"));
        pages.event(&added("S2", "search"));
        assert_eq!(listed(&pages), ["page_search_2"]);
        assert!(matches!(
            pages.route("page_search", &json!({})),
            Route::Gone
        ));

        pages.event(&navigated("S3", "https://shop.example/"));
        pages.event(&added("S3", "search"));
        assert_eq!(listed(&pages), ["page_search", "page_search_2"]);
        let routed = pages.route("page_search", &json!({}));
        assert!(matches!(routed, Route::Page(session, _) if session == "S3"));

        pages.event(&added("S4", "book"));
        pages.event(&removed("S4", "book"));
        pages.event(&added("S4", "book"));
        pages.event(&detached("S4"));
        pages.event(&added("S5", "book"));
        assert_eq!(
            listed(&pages),
            ["page_book_2", "page_search", "page_search_2"]
        );
    }

    // The order is the engine's on a navigation: the new address, then the old page's tools
    // removed, then the new page's added. The new page must not get the old page's names.
    #[test]
    fn a_tab_that_navigates_away_takes_no_name_to_the_next_page() {
        let mut pages = PageTools::default();
        pages.endpoint_tools(&json!([]), true);
        let visit = |pages: &mut PageTools, url: &str| {
            pages.event(&navigated("S1", url));
            pages.event(&removed("S1", "search"));
            pages.event(&added("S1", "search"));
            listed(pages)
        };
        assert_eq!(visit(&mut pages, "https://shop.example/"), ["page_search"]);
        assert_eq!(
            visit(&mut pages, "https://shop.example/cart"),
            ["page_search"]
        );
        assert_eq!(
            visit(&mut pages, "https://mall.example/"),
            ["page_search_2"]
        );
        assert!(matches!(
            pages.route("page_search", &json!({})),
            Route::Gone
        ));

        assert_eq!(
            visit(&mut pages, "data:text/html,<p>one</p>"),
            ["page_search_3"]
        );
        assert_eq!(
            visit(&mut pages, "data:text/html,<p>two</p>"),
            ["page_search_4"]
        );
        pages.event(&removed("S1", "search"));
        pages.event(&added("S1", "search"));
        assert_eq!(listed(&pages), ["page_search_4"]);
        assert_eq!(visit(&mut pages, "https://shop.example/"), ["page_search"]);
    }

    #[test]
    fn what_a_page_registers_is_cut_off_at_a_fixed_size() {
        let mut pages = PageTools::default();
        let wide = json!({"type": "object", "description": "x".repeat(MAX_SCHEMA)});
        let long = "é".repeat(MAX_DESCRIPTION + 10);
        pages.event(&tool("S1", "long", &long, wide));
        let listing = pages.listing();
        let described = listing[0]["description"].as_str().unwrap();
        let lead = "Provided by the open page, not by Kitesurf. ";
        assert_eq!(
            described.chars().count(),
            lead.chars().count() + MAX_DESCRIPTION
        );
        assert_eq!(
            listing[0]["inputSchema"],
            json!({"type": "object", "properties": {}})
        );

        for n in 0..MAX_TOOLS + 50 {
            pages.event(&tool("S1", &format!("t{n}"), "", json!({})));
        }
        assert_eq!(pages.listing().len(), MAX_TOOLS);
        let again = pages.event(&tool("S1", "long", "shorter", json!({})));
        assert!(matches!(again, Effect::Changed));
        assert_eq!(pages.listing().len(), MAX_TOOLS);

        pages.event(&detached("S1"));
        for n in 0..MAX_RETIRED {
            let name = format!("c{n}");
            pages.event(&tool("S2", &name, "", json!({})));
            pages.event(&removed("S2", &name));
        }
        assert!(pages.retired.len() <= MAX_RETIRED + MAX_TOOLS);
        let fresh = pages.event(&tool("S2", "fresh", "", json!({})));
        assert!(matches!(fresh, Effect::None));
        pages.event(&tool("S2", "c0", "", json!({})));
        assert_eq!(listed(&pages), ["page_c0"]);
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
        let stray = json!({"content": ["a", {"text": "no type"}]});
        let malformed = json!({"invocationId": "i5", "status": "Completed", "output": stray});
        assert_eq!(
            result(&malformed),
            json!({"content": [{"type": "text", "text": stray.to_string()}]})
        );
        let canceled = json!({"invocationId": "i4", "status": "Canceled"});
        assert_eq!(
            result(&canceled)["content"][0]["text"],
            "The page's tool ended as Canceled."
        );
    }
}
