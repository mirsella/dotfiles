use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fs,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

pub fn with_credential(file: &Path, variable: &str, argv: &[OsString]) -> Result<()> {
    let value = read_credential(file)?;
    let (program, args) = argv.split_first().context("Missing MCP command")?;
    Err(Command::new(program).args(args).env(variable, value).exec())
        .with_context(|| format!("Start MCP command {program:?}"))
}

fn read_credential(file: &Path) -> Result<String> {
    let value = fs::read_to_string(file)
        .with_context(|| format!("Read MCP credential at {}", file.display()))?;
    let value = value.trim_end_matches(['\r', '\n']);
    ensure!(
        !value.is_empty() && !value.contains(['\r', '\n', '\0']),
        "Expected a single nonempty MCP credential in {}",
        file.display()
    );
    Ok(value.to_owned())
}

/// One MCP server whose session must stay usable: `tool` is called without
/// arguments and every `expect` JSON pointer must hold the given value.
#[derive(Deserialize)]
struct HealthCheck {
    name: String,
    url: String,
    token_file: PathBuf,
    tool: String,
    #[serde(default)]
    expect: serde_json::Map<String, Value>,
}

/// Fails listing every unhealthy server; the unit pings healthchecks.io only
/// on success, so a dropped session surfaces as a missed ping.
pub fn health(config: &Path) -> Result<()> {
    let bytes = fs::read(config).with_context(|| format!("Read {}", config.display()))?;
    let checks: Vec<HealthCheck> =
        serde_json::from_slice(&bytes).with_context(|| format!("Parse {}", config.display()))?;
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .http_status_as_error(false)
        .build()
        .new_agent();
    let failures: Vec<String> = checks
        .iter()
        .filter_map(|check| {
            check_server(&agent, check)
                .err()
                .map(|error| format!("{}: {error:#}", check.name))
        })
        .collect();
    for failure in &failures {
        eprintln!("{failure}");
    }
    ensure!(
        failures.is_empty(),
        "{} MCP server(s) unhealthy",
        failures.len()
    );
    println!("{} MCP server(s) healthy", checks.len());
    Ok(())
}

fn check_server(agent: &ureq::Agent, check: &HealthCheck) -> Result<()> {
    let mut session = Session {
        agent,
        url: &check.url,
        token: read_credential(&check.token_file)?,
        id: None,
    };
    session.send(
        Some(1),
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "host-tools", "version": "1"}}),
    )?;
    session.send(None, "notifications/initialized", json!({}))?;
    let result = session.send(
        Some(2),
        "tools/call",
        json!({"name": check.tool, "arguments": {}}),
    )?;
    tool_result(&result, &check.expect)
}

/// A streamable-HTTP MCP session: the server may assign an `Mcp-Session-Id`
/// that every later request must echo.
struct Session<'a> {
    agent: &'a ureq::Agent,
    url: &'a str,
    token: String,
    id: Option<String>,
}

impl Session<'_> {
    /// Sends a request, or a notification when `id` is `None`.
    fn send(&mut self, id: Option<u64>, method: &str, params: Value) -> Result<Value> {
        let mut body = json!({"jsonrpc": "2.0", "method": method, "params": params});
        if let Some(id) = id {
            body["id"] = id.into();
        }
        let mut request = self
            .agent
            .post(self.url)
            .header("Authorization", format!("Bearer {}", self.token))
            .header("Accept", "application/json, text/event-stream");
        if let Some(session) = &self.id {
            request = request.header("Mcp-Session-Id", session);
        }
        let mut response = request
            .send_json(&body)
            .with_context(|| format!("{method} request"))?;
        let status = response.status();
        if let Some(value) = response.headers().get("mcp-session-id") {
            self.id = Some(value.to_str()?.to_owned());
        }
        let text = response.body_mut().read_to_string()?;
        ensure!(status.is_success(), "{method} returned HTTP {status}");
        match id {
            Some(id) => rpc_result(&text, id).with_context(|| format!("{method} response")),
            None => Ok(Value::Null),
        }
    }
}

/// Reads the JSON-RPC reply with `id` from a JSON or server-sent-events body.
fn rpc_result(text: &str, id: u64) -> Result<Value> {
    let messages: Vec<Value> = match serde_json::from_str(text) {
        Ok(value) => vec![value],
        Err(_) => text
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|data| serde_json::from_str(data.trim()).ok())
            .collect(),
    };
    let reply = messages
        .into_iter()
        .find(|message| message["id"] == id)
        .context("no reply")?;
    if let Some(error) = reply.get("error") {
        bail!("JSON-RPC error {error}");
    }
    reply.get("result").cloned().context("reply without result")
}

fn tool_result(result: &Value, expect: &serde_json::Map<String, Value>) -> Result<()> {
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    ensure!(result["isError"] != true, "tool error: {text}");
    let content = match result.get("structuredContent") {
        Some(structured) => structured.clone(),
        None => serde_json::from_str(text).unwrap_or(Value::Null),
    };
    for (pointer, wanted) in expect {
        let actual = content.pointer(pointer).unwrap_or(&Value::Null);
        ensure!(actual == wanted, "{pointer} is {actual}, expected {wanted}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_replies_from_json_and_event_streams() -> Result<()> {
        let plain = r#"{"jsonrpc":"2.0","id":2,"result":{"ok":true}}"#;
        assert_eq!(rpc_result(plain, 2)?, json!({"ok": true}));
        let stream = "data: \nid: 0/0\n\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"ok\":1}}\nid: 1/0\n";
        assert_eq!(rpc_result(stream, 2)?, json!({"ok": 1}));
        let error = r#"{"jsonrpc":"2.0","id":2,"error":{"code":-1,"message":"no"}}"#;
        assert!(rpc_result(error, 2).is_err());
        assert!(rpc_result(plain, 3).is_err());
        Ok(())
    }

    #[test]
    fn checks_expected_values_in_structured_or_text_content() -> Result<()> {
        let expect: serde_json::Map<String, Value> =
            serde_json::from_value(json!({"/google/connected": true}))?;
        let structured = json!({"content": [{"type": "text", "text": "Overall"}],
            "structuredContent": {"google": {"connected": true}}});
        tool_result(&structured, &expect)?;
        let text =
            json!({"content": [{"type": "text", "text": "{\"google\":{\"connected\":false}}"}]});
        assert!(tool_result(&text, &expect).is_err());
        let failed = json!({"isError": true, "content": [{"type": "text", "text": "boom"}]});
        assert!(tool_result(&failed, &serde_json::Map::new()).is_err());
        Ok(())
    }
}
