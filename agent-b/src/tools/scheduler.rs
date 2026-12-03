use crate::model::{ToolCall, ToolOutcome};
use anyhow::Result;
use futures_util::stream::{self, StreamExt};
use std::future::Future;
use tokio::sync::mpsc;

use super::{ToolContext, is_read_only};

/// Execute tool calls in model order, but allow bounded concurrency for
/// consecutive read-only calls. Write/Edit/Shell are barriers and run alone.
pub async fn run<F, Fut>(
    calls: Vec<ToolCall>,
    ctx: ToolContext,
    max_concurrency: usize,
    progress: mpsc::Sender<(usize, ToolOutcome)>,
    execute: F,
) -> Result<()>
where
    F: Fn(ToolCall, ToolContext) -> Fut + Send + Sync + Clone + 'static,
    Fut: Future<Output = ToolOutcome> + Send + 'static,
{
    let max_concurrency = max_concurrency.max(1);
    let mut index = 0usize;
    while index < calls.len() {
        if is_read_only(&calls[index].name) {
            let mut group = Vec::new();
            while index < calls.len() && is_read_only(&calls[index].name) {
                group.push((index, calls[index].clone()));
                index += 1;
            }
            let execute_for_group = execute.clone();
            let ctx_for_group = ctx.clone();
            let mut stream = stream::iter(group.into_iter().map(move |(idx, call)| {
                let execute = execute_for_group.clone();
                let ctx = ctx_for_group.clone();
                let cancel = ctx.cancel.clone();
                async move {
                    if cancel.is_cancelled() {
                        return (idx, ToolOutcome::cancelled(&call));
                    }
                    let outcome = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => ToolOutcome::cancelled(&call),
                        outcome = execute(call.clone(), ctx) => outcome,
                    };
                    (idx, outcome)
                }
            }))
            .buffer_unordered(max_concurrency);
            while let Some(item) = stream.next().await {
                if progress.send(item).await.is_err() {
                    return Ok(());
                }
            }
        } else {
            let call = calls[index].clone();
            let cancel = ctx.cancel.clone();
            let outcome = if cancel.is_cancelled() {
                ToolOutcome::cancelled(&call)
            } else {
                // Write/Edit/Shell are barriers. Do not drop them mid-operation from
                // the outside: that could hide a side effect that actually happened.
                // Shell observes the token itself and kills its process tree; file
                // edits are allowed to finish so their real result is recorded.
                execute(call, ctx.clone()).await
            };
            if progress.send((index, outcome)).await.is_err() {
                return Ok(());
            }
            index += 1;
        }
    }
    Ok(())
}
