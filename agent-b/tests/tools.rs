use seed::attachment::AttachmentStore;
use seed::model::{Part, ToolCall, ToolOutcome, parts_text};
use seed::session::SessionStore;
use seed::tools::{self, ToolContext};
use seed::util;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

async fn make_ctx(dir: &TempDir, supports_images: bool) -> ToolContext {
    let store = SessionStore::open_in_memory().await.unwrap();
    let attachments = Arc::new(AttachmentStore::new(dir.path().join("attachments")).unwrap());
    ToolContext {
        cwd: dir.path().to_path_buf(),
        session_id: "test-session".to_string(),
        attachments,
        store,
        observer_session: None,
        supports_images,
        shell_timeout: Duration::from_secs(10),
        max_read_lines: 200,
        output_bytes: 64 * 1024,
        cancel: CancellationToken::new(),
        semantic: None,
    }
}

fn tool_call(name: &str, arguments: Value) -> ToolCall {
    ToolCall {
        id: format!("call_{name}"),
        name: name.to_string(),
        arguments: arguments.clone(),
        raw_arguments: Some(arguments.to_string()),
    }
}

async fn run(ctx: &ToolContext, name: &str, arguments: Value) -> ToolOutcome {
    tools::execute(tool_call(name, arguments), ctx.clone()).await
}

#[tokio::test]
async fn write_read_and_chinese_filename() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir, false).await;
    let outcome = run(
        &ctx,
        "Write",
        json!({ "path": "中文.txt", "content": "第一行\n第二行\n" }),
    )
    .await;
    assert!(!outcome.is_error, "{}", parts_text(&outcome.parts));
    assert!(dir.path().join("中文.txt").exists());

    let outcome = run(
        &ctx,
        "Read",
        json!({ "path": "中文.txt", "offset": 2, "limit": 1 }),
    )
    .await;
    assert!(!outcome.is_error);
    let text = parts_text(&outcome.parts);
    assert!(text.contains("第二行"), "{text}");
    assert!(text.contains("     2\t"), "{text}");
}

#[tokio::test]
async fn edit_requires_unique_match() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir, false).await;
    let path = dir.path().join("dup.txt");
    std::fs::write(&path, "foo foo\n").unwrap();

    let outcome = run(
        &ctx,
        "Edit",
        json!({ "path": "dup.txt", "old_string": "foo", "new_string": "bar" }),
    )
    .await;
    assert!(outcome.is_error);
    assert!(parts_text(&outcome.parts).contains("匹配到 2 处"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "foo foo\n");

    let outcome = run(
        &ctx,
        "Edit",
        json!({ "path": "dup.txt", "old_string": "foo foo", "new_string": "bar" }),
    )
    .await;
    assert!(!outcome.is_error);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "bar\n");
}

#[tokio::test]
async fn preserves_crlf_and_existing_encoding() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir, false).await;
    let path = dir.path().join("crlf.txt");
    std::fs::write(&path, "a\r\nb\r\n").unwrap();
    let outcome = run(
        &ctx,
        "Edit",
        json!({ "path": "crlf.txt", "old_string": "b", "new_string": "c" }),
    )
    .await;
    assert!(!outcome.is_error);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "a\r\nc\r\n");

    let outcome = run(
        &ctx,
        "Write",
        json!({ "path": "crlf.txt", "content": "x\ny\n" }),
    )
    .await;
    assert!(!outcome.is_error);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "x\r\ny\r\n");

    let utf16 = dir.path().join("utf16.txt");
    let mut bytes = vec![0xFF, 0xFE];
    for unit in "hello 世界".encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    std::fs::write(&utf16, &bytes).unwrap();
    let outcome = run(
        &ctx,
        "Edit",
        json!({ "path": "utf16.txt", "old_string": "hello", "new_string": "hi" }),
    )
    .await;
    assert!(!outcome.is_error);
    let written = std::fs::read(&utf16).unwrap();
    assert_eq!(&written[..2], &[0xFF, 0xFE]);
    let decoded = util::read_text_file(&utf16).unwrap();
    assert_eq!(decoded.text, "hi 世界");
}

const PNG_1X1: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

#[tokio::test]
async fn read_returns_native_image_or_clear_limitation() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("pixel.png"), PNG_1X1).unwrap();
    let ctx = make_ctx(&dir, false).await;
    let outcome = run(&ctx, "Read", json!({ "path": "pixel.png" })).await;
    assert!(outcome.is_error);
    assert!(parts_text(&outcome.parts).contains("未启用图片"));

    let ctx = make_ctx(&dir, true).await;
    let outcome = run(&ctx, "Read", json!({ "path": "pixel.png" })).await;
    assert!(!outcome.is_error);
    let Part::Image {
        attachment_id,
        mime,
        ..
    } = &outcome.parts[0]
    else {
        panic!("expected image part, got {:?}", outcome.parts);
    };
    assert_eq!(mime, "image/png");
    let encoded = ctx
        .attachments
        .load_base64(&ctx.session_id, attachment_id)
        .await
        .unwrap();
    assert!(!encoded.is_empty());
}

#[tokio::test]
async fn grep_and_glob_find_files() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir, false).await;
    std::fs::create_dir(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/a.rs"),
        "fn main() {\n    let needle = 1;\n}\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("src/b.txt"), "nothing\n").unwrap();

    let outcome = run(
        &ctx,
        "Grep",
        json!({ "pattern": "needle", "glob": "**/*.rs" }),
    )
    .await;
    assert!(!outcome.is_error);
    let text = parts_text(&outcome.parts);
    assert!(text.contains("src/a.rs:2"), "{text}");

    let outcome = run(&ctx, "Glob", json!({ "pattern": "**/*.rs" })).await;
    assert!(!outcome.is_error);
    let text = parts_text(&outcome.parts);
    assert!(text.contains("src/a.rs"));
    assert!(!text.contains("src/b.txt"));
}

#[tokio::test]
async fn shell_reports_exit_and_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir, false).await;
    let command = if cfg!(windows) {
        "Write-Output hello"
    } else {
        "echo hello"
    };
    let outcome = run(&ctx, "Shell", json!({ "command": command })).await;
    assert!(!outcome.is_error, "{}", parts_text(&outcome.parts));
    let text = parts_text(&outcome.parts);
    assert!(text.contains("exit_code: 0"), "{text}");
    assert!(text.contains("hello"), "{text}");

    let slow = if cfg!(windows) {
        "Start-Sleep -Seconds 10"
    } else {
        "sleep 10"
    };
    let started = std::time::Instant::now();
    let outcome = run(
        &ctx,
        "Shell",
        json!({ "command": slow, "timeout_ms": 1000 }),
    )
    .await;
    assert!(outcome.is_error);
    assert!(parts_text(&outcome.parts).contains("timeout"));
    assert!(started.elapsed() < Duration::from_secs(8));
}

#[tokio::test]
async fn read_respects_line_limits() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir, false).await;
    let path = dir.path().join("lines.txt");
    std::fs::write(&path, "one\ntwo\nthree\nfour\n").unwrap();
    let outcome = run(
        &ctx,
        "Read",
        json!({ "path": "lines.txt", "offset": 2, "limit": 2 }),
    )
    .await;
    let text = parts_text(&outcome.parts);
    assert!(text.contains("two"));
    assert!(text.contains("three"));
    assert!(!text.contains("four"));
    assert!(!text.contains("one"));
    assert!(Path::new(&ctx.cwd).join("lines.txt").exists());
}
