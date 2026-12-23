//! Runs the real `nova` command against a small server that plays back answers in the Responses API's format.
use std::{fs, io::{BufRead, BufReader, Read, Write}, net::TcpListener, path::Path, process::{Command, Output, Stdio}, sync::{Arc, Mutex}, thread};

use serde_json::{Value, json};
use tempfile::TempDir;

struct Nova {
    home: TempDir,
    work: TempDir,
    address: String,
    requests: Arc<Mutex<Vec<Value>>>,
}

fn shell(arguments: Value) -> Value {
    json!({ "type": "function_call", "id": "fc", "call_id": "c1", "name": "shell", "arguments": arguments.to_string(), "status": "completed" })
}

fn patch(text: &str) -> Value {
    json!({ "type": "function_call", "id": "fc", "call_id": "c2", "name": "apply_patch", "arguments": json!({ "input": text }).to_string(), "status": "completed" })
}

fn say(text: &str) -> Value {
    json!({ "type": "message", "id": "m", "role": "assistant", "status": "completed", "content": [{ "type": "output_text", "text": text, "annotations": [], "logprobs": [] }] })
}

const TOO_LONG: &str = "too long";

impl Nova {
    /// Each request gets the next answer.
    fn new(answers: Vec<Value>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/v1", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(vec![]));
        let seen = requests.clone();
        thread::spawn(move || {
            let mut answers = answers.into_iter();
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                        length = n.trim().parse().unwrap();
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let body: Value = serde_json::from_slice(&body).unwrap_or_default();
                let streamed = body["stream"] == true;
                seen.lock().unwrap().push(body);
                let output = answers.next().expect("one more request than expected");
                let (status, kind, text) = if output == TOO_LONG {
                    ("400 Bad Request", "application/json", json!({ "error": { "message": "This is more than the model's context.", "type": "invalid_request_error", "code": "context_length_exceeded" } }).to_string())
                } else {
                    let response = json!({ "id": "r", "object": "response", "created_at": 0, "model": "m", "status": "completed", "output": [output],
                        "usage": { "input_tokens": 10, "output_tokens": 5, "total_tokens": 15, "input_tokens_details": { "cached_tokens": 4 }, "output_tokens_details": { "reasoning_tokens": 1 } } });
                    if streamed {
                        let events = [
                            json!({ "type": "response.output_item.done", "sequence_number": 0, "output_index": 0, "item": output }),
                            json!({ "type": "response.completed", "sequence_number": 1, "response": response }),
                        ];
                        ("200 OK", "text/event-stream", events.iter().map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap())).collect())
                    } else {
                        ("200 OK", "application/json", response.to_string())
                    }
                };
                write!(stream, "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len()).unwrap();
            }
        });
        Self { home: tempfile::tempdir().unwrap(), work: tempfile::tempdir().unwrap(), address, requests }
    }

    fn exec(&self, args: &[&str]) -> Output {
        let output = Command::new(env!("CARGO_BIN_EXE_nova"))
            .args(["exec", "-m", "m", "-C"])
            .arg(self.work.path())
            .args(args)
            .env("NOVA_HOME", self.home.path())
            .env("TENSORAI_BASE_URL", &self.address)
            .env("TENSORAI_API_KEY", "secret-key")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        println!("{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        output
    }

    /// What the model was told a tool did, in the request after it.
    fn result(&self, request: usize) -> String {
        let requests = self.requests.lock().unwrap();
        requests[request]["input"].as_array().unwrap().last().unwrap()["output"].as_str().unwrap().to_string()
    }

    fn file(&self, name: &str) -> std::path::PathBuf {
        self.work.path().join(name)
    }
}

fn stdout(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

#[test]
fn does_a_task() {
    let nova = Nova::new(vec![
        shell(json!({ "command": "cat a.txt; echo \"[$TENSORAI_API_KEY]\"" })),
        patch("*** Begin Patch\n*** Update File: a.txt\n@@\n-old\n+new\n*** Add File: b/c.txt\n+hi\n*** End Patch"),
        say("Done."),
    ]);
    fs::write(nova.file("a.txt"), "old\n").unwrap();
    fs::write(nova.file("AGENTS.md"), "Always be kind.").unwrap();
    let output = nova.exec(&["-s", "workspace-write", "--search", "change it"]);
    assert_eq!((stdout(&output), output.status.success()), ("Done.\n", true));
    assert_eq!(fs::read_to_string(nova.file("a.txt")).unwrap(), "new\n");
    assert_eq!(fs::read_to_string(nova.file("b/c.txt")).unwrap(), "hi\n");
    assert!(nova.result(1).starts_with("Exit code: 0") && nova.result(1).ends_with("old\n[]\n"), "the key is hidden");
    assert_eq!(nova.result(2), "M a.txt\nA b/c.txt\n");

    let requests = nova.requests.lock().unwrap();
    assert!(requests[0]["input"][0].to_string().contains("Always be kind."));
    let tools: Vec<&str> = requests[0]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().or(t["type"].as_str()).unwrap()).collect();
    assert_eq!(tools, ["shell", "apply_patch", "web_search"]);
    assert!(requests[0]["tools"][0]["parameters"]["properties"]["sandbox_permissions"].is_null(), "exec can't ask");
    // The start of every request stays the same, so servers can reuse what they already read.
    assert_eq!(requests[0]["instructions"], requests[2]["instructions"]);
    assert_eq!(requests[2]["input"].as_array().unwrap()[..4], requests[1]["input"].as_array().unwrap()[..4]);
}

#[test]
fn prints_events_and_saves_the_answer() {
    let nova = Nova::new(vec![shell(json!({ "command": "exit 3" })), say("Done.")]);
    let answer = nova.file("answer.txt");
    let output = nova.exec(&["--json", "-o", answer.to_str().unwrap(), "try"]);
    let events: Vec<Value> = stdout(&output).lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["thread.started", "turn.started", "item.started", "item.completed", "item.completed", "turn.completed"]);
    assert_eq!(events[2]["item"]["id"], events[3]["item"]["id"]);
    assert_eq!(events[3]["item"], json!({ "id": "item_1", "type": "command_execution", "command": "exit 3", "aggregated_output": "", "exit_code": 3, "status": "failed" }));
    assert_eq!(events[4]["item"]["text"], "Done.");
    assert_eq!(events[5]["usage"], json!({ "input_tokens": 20, "cached_input_tokens": 8, "output_tokens": 10, "reasoning_output_tokens": 2 }));
    assert_eq!(fs::read_to_string(answer).unwrap(), "Done.");
    let session = nova.home.path().join(format!("sessions/{}.jsonl", events[0]["thread_id"].as_str().unwrap()));
    assert_eq!(fs::read_to_string(session).unwrap().lines().count(), 5);
}

#[test]
fn the_sandbox_keeps_files_safe() {
    let outside = tempfile::tempdir_in(std::env::var("HOME").unwrap()).unwrap();
    let there = outside.path().join("x");
    let nova = Nova::new(vec![shell(json!({ "command": format!("echo 1 > in.txt; echo 1 > '{}'; echo 1 > .git/hooks/post-commit; echo 1 > \"$NOVA_HOME/config.toml\"", there.display()) })), say("ok")]);
    fs::create_dir_all(nova.file(".git/hooks")).unwrap();
    nova.exec(&["-s", "workspace-write", "go"]);
    assert!(nova.file("in.txt").exists() && !there.exists());
    assert!(!nova.file(".git/hooks/post-commit").exists() && !nova.home.path().join("config.toml").exists());
    assert!(nova.result(1).contains("nobody can be asked"));

    // Unless the settings allow a folder.
    let nova = Nova::new(vec![shell(json!({ "command": format!("echo 1 > '{}'", there.display()) })), say("ok")]);
    nova.exec(&["-s", "workspace-write", "-c", &format!("sandbox_workspace_write.writable_roots=['{}']", outside.path().display()), "go"]);
    assert!(there.exists());

    // Without a choice, exec only reads.
    let nova = Nova::new(vec![shell(json!({ "command": "echo 1 > in.txt" })), patch("*** Begin Patch\n*** Add File: b.txt\n+b\n*** End Patch"), say("ok")]);
    nova.exec(&["go"]);
    assert!(!nova.file("in.txt").exists() && !nova.file("b.txt").exists());
    assert!(nova.result(2).contains("nobody can be asked"), "{}", nova.result(2));
}

#[test]
fn a_patch_cant_leave_the_folder() {
    let outside = tempfile::tempdir_in(std::env::var("HOME").unwrap()).unwrap();
    let there = outside.path().join("x.txt");
    let nova = Nova::new(vec![patch(&format!("*** Begin Patch\n*** Add File: {}\n+b\n*** End Patch", there.display())), say("ok")]);
    nova.exec(&["-s", "workspace-write", "go"]);
    assert!(!there.exists());
}

#[test]
fn the_sandbox_has_no_network() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let command = format!("exec 3<>/dev/tcp/127.0.0.1/{} && echo connected", listener.local_addr().unwrap().port());
    for (settings, connects) in [(vec![], false), (vec!["-c", "sandbox_workspace_write.network_access=true"], true)] {
        let nova = Nova::new(vec![shell(json!({ "command": command })), say("ok")]);
        nova.exec(&[&["-s", "workspace-write"], &settings[..], &["go"]].concat());
        assert_eq!(nova.result(1).contains("\nconnected"), connects);
    }
}

#[test]
fn summarizes_when_its_too_long() {
    let nova = Nova::new(vec![shell(json!({ "command": "echo hi" })), json!(TOO_LONG), say("We said hi."), say("Done.")]);
    assert_eq!(stdout(&nova.exec(&["say hi"])), "Done.\n");
    let requests = nova.requests.lock().unwrap();
    assert!(requests[2]["input"].as_str().unwrap().contains("echo hi"), "{}", requests[2]);
    let input = requests[3]["input"].as_array().unwrap();
    assert_eq!(input.len(), 1);
    let text = input[0].to_string();
    assert!(text.contains("We said hi.") && text.contains("say hi"));
}

#[test]
fn survives_a_bad_call_and_makes_json() {
    let bad = json!({ "type": "function_call", "id": "fc", "call_id": "c1", "name": "shell", "arguments": "{oops", "status": "completed" });
    let nova = Nova::new(vec![bad, say("Four."), say("{\"n\":4}")]);
    let schema = nova.file("schema.json");
    fs::write(&schema, r#"{"type":"object","properties":{"n":{"type":"integer"}},"required":["n"],"additionalProperties":false}"#).unwrap();
    assert_eq!(stdout(&nova.exec(&["--output-schema", schema.to_str().unwrap(), "count"])), "{\"n\":4}\n");
    assert!(nova.result(1).contains("arguments aren't right"));
    let requests = nova.requests.lock().unwrap();
    assert_eq!(requests[1]["input"][1]["arguments"], "{}");
    assert_eq!(requests[2]["text"]["format"]["type"], "json_schema");
    assert!(requests[2]["tools"].is_null());
}

#[test]
fn reads_a_pipe_but_doesnt_wait_for_a_socket() {
    let run = |input: Stdio, nova: &Nova| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_nova"));
        command.args(["exec", "-m", "m", "look"]).current_dir(nova.work.path()).env("NOVA_HOME", nova.home.path()).env("TENSORAI_BASE_URL", &nova.address);
        command.stdin(input).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
    };
    let nova = Nova::new(vec![say("ok"), say("ok")]);
    let mut child = run(Stdio::piped(), &nova);
    child.stdin.take().unwrap().write_all(b"some lines").unwrap();
    assert!(child.wait().unwrap().success());
    assert!(nova.requests.lock().unwrap()[0].to_string().contains("some lines"));

    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    assert!(run(std::os::fd::OwnedFd::from(theirs).into(), &nova).wait().unwrap().success());
    drop(ours); // Open until here.
}

#[test]
fn explains_mistakes() {
    let run = |args: &[&str], home: &Path| {
        let output = Command::new(env!("CARGO_BIN_EXE_nova")).args(args).env("NOVA_HOME", home).env("TENSORAI_BASE_URL", "http://127.0.0.1:9/v1").stdin(Stdio::null()).output().unwrap();
        assert!(!output.status.success());
        String::from_utf8(output.stderr).unwrap()
    };
    let home = tempfile::tempdir().unwrap();
    assert!(run(&["exec", "-m", "m", "-s", "all", "x"], home.path()).contains("must be read-only"));
    assert!(run(&["-a", "never", "exec", "-m", "m", "x"], home.path()).contains("can't ask anyone"));
    assert!(run(&["exec", "-m", "m"], home.path()).contains("the task is empty"));
    assert!(run(&["fix it"], home.path()).contains("nova exec"));
}
