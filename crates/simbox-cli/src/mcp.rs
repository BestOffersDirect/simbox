//! MCP stdio framing: one bounded JSON-RPC message per line, no stdout logging.
use super::Action;
use serde_json::{Value, json};
use std::io::{self, BufRead, Read, Write};

const MAX_LINE: u64 = 1024 * 1024;
const VERSION: &str = "2025-11-25";

fn tools() -> Value {
    let string = json!({"type":"string","minLength":1});
    let pin = json!({"type":"string","pattern":"^[0-9a-f]{64}$","description":"Trusted digest. Defaults to SPEC.sha256"});
    let argv = json!({"type":"array","items":{"type":"string"},"minItems":1});
    let tool = |name: &str, description: &str, properties: Value, required: &[&str]| {
        json!({
            "name":name,"description":description,"inputSchema":{
                "type":"object","properties":properties,"required":required,"additionalProperties":false
            }
        })
    };
    json!([
        tool(
            "simbox_discover",
            "List available local capabilities and limits.",
            json!({}),
            &[]
        ),
        tool(
            "simbox_diff",
            "Find the first semantic difference between two directories.",
            json!({"world_a":string,"world_b":string}),
            &["world_a", "world_b"]
        ),
        tool(
            "simbox_verify",
            "Check a pinned .simspec. Provide before for preservation.",
            json!({"world":string,"before":string,"spec":string,"spec_sha256":pin}),
            &["spec", "world"]
        ),
        tool(
            "simbox_equiv",
            "Execute two trusted local argv arrays in separate copies and compare.",
            json!({"from":string,"old":argv,"new":argv,"spec":string,"spec_sha256":pin,"seed":{"type":"integer","minimum":0}}),
            &["from", "old", "new"]
        ),
        tool(
            "simbox_shrink",
            "Replay trusted argv with JSON trace on stdin. Exit 1 with failure_id to reproduce.",
            json!({"trace":string,"cmd":argv,"retries":{"type":"integer","minimum":1,"maximum":10}}),
            &["trace", "cmd"]
        ),
        tool(
            "simbox_bisect",
            "Verify an ordered history and recheck the boundary.",
            json!({"history":string,"spec":string,"spec_sha256":pin}),
            &["history", "spec"]
        )
    ])
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn content(value: Value, is_error: bool) -> Value {
    json!({"content":[{"type":"text","text":value.to_string()}],"structuredContent":value,"isError":is_error})
}

fn call(params: &Value) -> Result<Value, String> {
    let name = params["name"].as_str().ok_or("expected tool name")?;
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if !args.is_object() {
        return Err("arguments must be an object".into());
    }
    if name == "simbox_discover" {
        if args != json!({}) {
            return Err("discover takes no arguments".into());
        }
        let all = tools();
        let names = all
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| &t["name"])
            .collect::<Vec<_>>();
        return Ok(content(
            json!({"tools":names,"version":env!("CARGO_PKG_VERSION"),"max_request_bytes":MAX_LINE,"command_timeout_seconds":30,"execution":"trusted local argv"}),
            false,
        ));
    }
    let verb = name.strip_prefix("simbox_").ok_or("unknown tool")?;
    let action: Action = serde_json::from_value(json!({(verb):args})).map_err(|e| e.to_string())?;
    Ok(match action.execute() {
        Ok(report) => content(report.data, false),
        Err(e) => content(
            json!({"ok":false,"type":"verification","error":e.to_string()}),
            true,
        ),
    })
}

fn respond(req: Value) -> Option<Value> {
    let Some(method) = req["method"].as_str() else {
        return Some(error(&Value::Null, -32600, "Invalid Request"));
    };
    let id = &req["id"];
    if req["jsonrpc"] != "2.0" || !(id.is_null() || id.is_string() || id.is_number()) {
        return Some(error(&Value::Null, -32600, "Invalid Request"));
    }
    // Notifications never trigger commands, including malformed tools/call.
    req.get("id")?;
    if req.get("params").is_some_and(|p| !p.is_object()) {
        return Some(error(id, -32602, "Invalid params"));
    }
    let params = &req["params"];
    let result = match method {
        "initialize" => {
            let version = match params["protocolVersion"].as_str() {
                Some(v @ ("2024-11-05" | "2025-03-26" | "2025-06-18")) => v,
                _ => VERSION,
            };
            json!({"protocolVersion":version,"capabilities":{"tools":{"listChanged":false}},
                "serverInfo":{"name":"simbox","version":env!("CARGO_PKG_VERSION")}})
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools":tools()}),
        "tools/call" => match call(params) {
            Ok(v) => v,
            Err(e) => return Some(error(id, -32602, &e)),
        },
        _ => return Some(error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

pub fn serve() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = input
            .by_ref()
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(());
        }
        let reply = if n as u64 > MAX_LINE {
            if !line.ends_with(b"\n") {
                input.skip_until(b'\n')?;
            }
            Some(error(&Value::Null, -32600, "Request exceeds 1 MiB"))
        } else {
            match serde_json::from_slice(&line) {
                Ok(req) => respond(req),
                Err(_) => Some(error(&Value::Null, -32700, "Parse error")),
            }
        };
        if let Some(reply) = reply {
            serde_json::to_writer(&mut output, &reply)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}
