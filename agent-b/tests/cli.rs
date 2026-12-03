use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn start_mock() -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}/v1");
    let handle = std::thread::spawn(move || {
        let Ok((mut socket, _)) = listener.accept() else {
            return;
        };
        let mut buffer = [0u8; 8192];
        let _ = socket.read(&mut buffer);
        let body = concat!(
            "data: {\"id\":\"x\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hello cli\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"x\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2,\"total_tokens\":12}}\n\n",
            "data: [DONE]\n\n"
        );
        let head =
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
        let _ = socket.write_all(head.as_bytes());
        let _ = socket.write_all(body.as_bytes());
        let _ = socket.flush();
    });
    (url, handle)
}

fn write_config(home: &Path, base_url: &str) {
    let config = format!(
        r#"
[core]
max_concurrency = 4
shell_timeout_ms = 5000
log = "off"

[defaults]
model = "mock"

[[models]]
name = "mock"
protocol = "openai_chat"
base_url = "{base_url}"
model = "mock-1"
api_key = "test-key"
context_window = 100000
max_output_tokens = 128
"#
    );
    std::fs::write(home.join("config.toml"), config).unwrap();
}

#[test]
fn cli_run_streams_answer_and_exits_zero() {
    let (base_url, server) = start_mock();
    let home = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_config(home.path(), &base_url);

    let output = Command::new(env!("CARGO_BIN_EXE_seed"))
        .arg("run")
        .arg("hello")
        .current_dir(project.path())
        .env("SEED_HOME", home.path())
        .env("RUST_LOG", "off")
        .output()
        .expect("run seed binary");
    server.join().unwrap();

    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("hello cli"), "{stdout}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("[turn] completed"), "{stderr}");
    assert!(home.path().join("seed.db").exists());
}

#[test]
fn cli_models_lists_profiles_without_api_key() {
    let home = TempDir::new().unwrap();
    write_config(home.path(), "http://127.0.0.1:1/v1");
    let output = Command::new(env!("CARGO_BIN_EXE_seed"))
        .arg("models")
        .env("SEED_HOME", home.path())
        .env("RUST_LOG", "off")
        .output()
        .expect("run seed binary");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("mock"));
    assert!(!stdout.contains("test-key"));
}
