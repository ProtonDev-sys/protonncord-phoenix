//! The program itself, started as an AI tool starts it and spoken to over
//! its standard input and output. There is no plugin here to ask: what
//! needs none is answered, and a tool says that DiscordMCP has not run.

use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

#[test]
fn the_program_speaks_mcp_over_its_standard_streams() {
    let folder = std::env::temp_dir().join(format!("protonncord-mcp-stdio-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let mut server = Command::new(env!("CARGO_BIN_EXE_protonncord-discord-mcp"))
        .env("PROTONNCORD_DISCORD_MCP_DIR", &folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = server.stdin.take().unwrap();
    let mut lines = BufReader::new(server.stdout.take().unwrap()).lines();
    let mut say = |line: String| writeln!(input, "{line}").unwrap();
    let mut hear = || serde_json::from_str::<Value>(&lines.next().expect("an answer").unwrap()).unwrap();

    say(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } }).to_string());
    let hello = hear();
    assert_eq!(hello["id"], 1);
    assert_eq!(hello["result"]["serverInfo"], json!({ "name": "discord-mcp", "version": env!("CARGO_PKG_VERSION") }));

    // A notification is not answered: the next answer is to the next request.
    say(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string());
    say(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }).to_string());
    let listed = hear();
    assert_eq!(listed["id"], 2);
    assert_eq!(listed["result"]["tools"].as_array().unwrap().len(), 100);

    say("{not json".to_owned());
    assert_eq!(hear()["error"]["code"], -32700);

    say(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "discord_connection_status", "arguments": {} } }).to_string());
    let status = hear();
    assert_eq!(status["id"], 3);
    assert_eq!(status["result"]["isError"], true);
    assert!(status["result"]["content"][0]["text"].as_str().unwrap().contains("has not run yet"));

    // With its input closed it ends by itself.
    drop(say);
    drop(input);
    assert!(server.wait().unwrap().success());
    assert!(!folder.exists(), "it made a folder nobody asked it for");
}
