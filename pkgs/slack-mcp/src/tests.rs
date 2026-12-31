//! The tools against a stand-in for Slack.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use rmcp::ServiceExt;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::slack::Slack;
use crate::tools::Server;

type Fields = HashMap<String, String>;

#[derive(Default)]
struct Seen {
    calls: Vec<(String, Fields)>,
    uploads: Vec<(bool, Bytes)>,
    limited: bool,
    /// Seconds the first call is told to wait.
    wait: u8,
}

type Shared = Arc<Mutex<Seen>>;

async fn method(
    State(seen): State<Shared>,
    Path(method): Path<String>,
    headers: HeaderMap,
    Form(fields): Form<Fields>,
) -> Response {
    let mut seen = seen.lock().unwrap();
    if !std::mem::replace(&mut seen.limited, true) {
        let wait = [("retry-after", seen.wait.to_string())];
        return (StatusCode::TOO_MANY_REQUESTS, wait).into_response();
    }
    let here = format!("http://{}", headers["host"].to_str().unwrap());
    let file = fields.get("file").cloned();
    seen.calls.push((method.clone(), fields));
    Json(match method.as_str() {
        "auth.test" => json!({ "ok": true, "url": "https://team.slack.com/" }),
        "files.getUploadURLExternal" => {
            let id = format!("F{}", seen.uploads.len());
            json!({ "ok": true, "file_id": id, "upload_url": format!("{here}/upload") })
        }
        "files.info" if file.as_deref() == Some("FELSEWHERE") => {
            json!({ "ok": true, "file": { "id": file, "url_private": "https://example.com/a" } })
        }
        "files.info" => json!({ "ok": true, "file": {
            "id": file, "name": "../notes.txt", "url_private": format!("{here}/content"),
            "shares": { "private": { "D00000000": [{ "ts": "1.000002" }] } },
        } }),
        "pins.add" => json!({ "ok": false, "error": "missing_scope", "needed": "pins:write" }),
        _ => json!({ "ok": true }),
    })
    .into_response()
}

async fn upload(State(seen): State<Shared>, headers: HeaderMap, body: Bytes) {
    seen.lock()
        .unwrap()
        .uploads
        .push((headers.contains_key("authorization"), body));
}

struct Desk {
    seen: Shared,
    folder: tempfile::TempDir,
    input: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    output: tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
}

impl Desk {
    async fn new() -> Self {
        let seen = Shared::default();
        let app = Router::new()
            .route("/api/{method}", post(method))
            .route("/upload", post(upload))
            .route("/content", get(async || "hello"))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let slack = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir(folder.path().join("up")).unwrap();
        let server = Server {
            slack: Slack::new(&format!("{slack}/api"), &slack, "xoxp-test".into()).unwrap(),
            uploads: folder.path().join("up"),
            downloads: folder.path().join("down"),
        };
        let (client, end) = tokio::io::duplex(1 << 16);
        tokio::spawn(async move { server.serve(end).await.unwrap().waiting().await });
        let (output, input) = tokio::io::split(client);
        let mut desk = Self {
            seen,
            folder,
            input,
            output: BufReader::new(output).lines(),
        };
        let hello = json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": { "name": "test", "version": "1" },
        });
        desk.request("initialize", hello).await;
        desk.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .await;
        desk
    }

    async fn send(&mut self, message: Value) {
        self.input
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.send(json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }))
            .await;
        let line = self.output.next_line().await.unwrap().unwrap();
        serde_json::from_str::<Value>(&line).unwrap()["result"].take()
    }

    /// What the tool answered, or its error.
    async fn tool(&mut self, name: &str, arguments: Value) -> Result<Value, String> {
        let params = json!({ "name": name, "arguments": arguments });
        let mut result = self.request("tools/call", params).await;
        if result["isError"] == true {
            return Err(result["content"][0]["text"].as_str().unwrap().to_owned());
        }
        Ok(result["structuredContent"].take())
    }

    fn calls(&self, method: &str) -> Vec<Fields> {
        let seen = self.seen.lock().unwrap();
        seen.calls
            .iter()
            .filter(|(called, _)| called == method)
            .map(|(_, f)| f.clone())
            .collect()
    }
}

#[tokio::test]
async fn several_files_arrive_as_one_message() {
    let mut desk = Desk::new().await;
    for name in ["a.png", "b.png"] {
        std::fs::write(desk.folder.path().join("up").join(name), name).unwrap();
    }
    let files = json!([{ "path": "a.png" }, { "path": "b.png", "title": "Second" }]);
    let message = json!({ "channel": "D00000000", "text": "both", "files": files });
    let sent = desk.tool("send_message", message).await.unwrap();
    assert_eq!(
        sent["link"],
        "https://team.slack.com/archives/D00000000/p1000002"
    );
    let shared = desk.calls("files.completeUploadExternal");
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0]["initial_comment"], "both");
    let listed: Value = serde_json::from_str(&shared[0]["files"]).unwrap();
    assert_eq!(
        listed,
        json!([{ "id": "F0", "title": "a.png" }, { "id": "F1", "title": "Second" }])
    );
    let uploads = desk.seen.lock().unwrap().uploads.clone();
    assert_eq!(uploads, [(false, "a.png".into()), (false, "b.png".into())]);
}

#[tokio::test]
async fn only_the_upload_folder_can_be_sent() {
    let mut desk = Desk::new().await;
    std::fs::write(desk.folder.path().join("secret"), "x").unwrap();
    std::fs::write(desk.folder.path().join("up/ok"), "x").unwrap();
    std::os::unix::fs::symlink("../secret", desk.folder.path().join("up/link")).unwrap();
    for path in ["../secret", "link"] {
        let files = json!([{ "path": "ok" }, { "path": path }]);
        let refused = desk
            .tool(
                "send_message",
                json!({ "channel": "D00000000", "files": files }),
            )
            .await;
        assert!(refused.unwrap_err().contains("is not in"));
    }
    assert!(desk.calls("files.getUploadURLExternal").is_empty());
}

#[tokio::test]
async fn downloads_stay_in_their_folder_and_the_token_with_slack() {
    let mut desk = Desk::new().await;
    let saved = desk
        .tool("download_file", json!({ "file": "F1" }))
        .await
        .unwrap();
    let path = desk.folder.path().join("down/F1-.._notes.txt");
    assert_eq!(saved["path"], path.to_str().unwrap());
    assert_eq!(std::fs::read_to_string(path).unwrap(), "hello");
    let refused = desk
        .tool("download_file", json!({ "file": "FELSEWHERE" }))
        .await;
    assert!(refused.unwrap_err().contains("hosted outside Slack"));
}

#[tokio::test]
async fn a_cancelled_message_is_not_sent() {
    let mut desk = Desk::new().await;
    desk.seen.lock().unwrap().wait = 1;
    let message = json!({ "channel": "D00000000", "text": "late" });
    let call = json!({ "name": "send_message", "arguments": message });
    desk.send(json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call }))
        .await;
    while !desk.seen.lock().unwrap().limited {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let cancel = json!({ "requestId": 7 });
    desk.send(json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": cancel }))
        .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(desk.seen.lock().unwrap().calls.is_empty());
}

#[tokio::test]
async fn api_explains_refusals_and_keeps_the_token_alive() {
    let mut desk = Desk::new().await;
    let refused = desk
        .tool("api", json!({ "method": "pins.add" }))
        .await
        .unwrap_err();
    assert_eq!(
        refused,
        "pins.add: missing_scope, the Slack app needs the pins:write scope"
    );
    for method in ["auth.revoke", "Auth.Revoke", "../auth.revoke"] {
        assert!(desk.tool("api", json!({ "method": method })).await.is_err());
    }
    assert!(desk.calls("auth.revoke").is_empty());
}
