#[cfg(test)]
mod tests {
    use crate::attachment::AttachmentStore;
    use crate::model::{ToolCall, ToolOutcome};
    use crate::session::SessionStore;
    use crate::tools::ToolContext;
    use crate::tools::scheduler::run;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    fn call(id: &str, name: &str) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            name: name.to_string(),
            arguments: serde_json::json!({}),
            raw_arguments: None,
        }
    }

    #[tokio::test]
    async fn bounds_concurrency_and_serializes_barriers() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open_in_memory().await.unwrap();
        let attachments = Arc::new(AttachmentStore::new(dir.path().join("attachments")).unwrap());
        let ctx = ToolContext {
            cwd: dir.path().to_path_buf(),
            session_id: "s".to_string(),
            attachments,
            store,
            observer_session: None,
            supports_images: false,
            shell_timeout: Duration::from_secs(10),
            max_read_lines: 100,
            output_bytes: 64 * 1024,
            cancel: CancellationToken::new(),
            semantic: None,
        };

        let calls = vec![
            call("1", "Read"),
            call("2", "Read"),
            call("3", "Read"),
            call("4", "Read"),
            call("5", "Shell"),
            call("6", "Glob"),
            call("7", "Glob"),
        ];
        let active = Arc::new(AtomicUsize::new(0));
        let maximum = Arc::new(AtomicUsize::new(0));
        let barrier_violation = Arc::new(AtomicBool::new(false));
        let order = Arc::new(Mutex::new(Vec::new()));

        let active_for_exec = active.clone();
        let maximum_for_exec = maximum.clone();
        let violation_for_exec = barrier_violation.clone();
        let order_for_exec = order.clone();
        let execute = move |call: ToolCall, _ctx: ToolContext| {
            let active = active_for_exec.clone();
            let maximum = maximum_for_exec.clone();
            let violation = violation_for_exec.clone();
            let order = order_for_exec.clone();
            async move {
                let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                maximum.fetch_max(current, Ordering::SeqCst);
                if call.name == "Shell" && current > 1 {
                    violation.store(true, Ordering::SeqCst);
                }
                order.lock().unwrap().push(format!("start:{}", call.id));
                tokio::time::sleep(Duration::from_millis(80)).await;
                active.fetch_sub(1, Ordering::SeqCst);
                order.lock().unwrap().push(format!("end:{}", call.id));
                ToolOutcome::text(call.name)
            }
        };

        let (tx, mut rx) = mpsc::channel(16);
        run(calls, ctx, 2, tx, execute).await.unwrap();
        let mut received = Vec::new();
        while let Some(item) = rx.recv().await {
            received.push(item);
        }
        assert_eq!(received.len(), 7);
        assert_eq!(maximum.load(Ordering::SeqCst), 2);
        assert!(!barrier_violation.load(Ordering::SeqCst));
        let order = order.lock().unwrap();
        let shell_start = order.iter().position(|x| x == "start:5").unwrap();
        for id in ["1", "2", "3", "4"] {
            let end = order
                .iter()
                .position(|x| x == &format!("end:{id}"))
                .unwrap();
            assert!(end < shell_start, "read {id} finished after Shell started");
        }
    }
}
