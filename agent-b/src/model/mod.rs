pub mod client;
pub mod openai_chat;
pub mod openai_responses;
pub mod sse;
pub mod types;
pub mod usage;

pub use client::{ModelClient, ModelStream};
pub use types::*;

use crate::model::sse::SseEvent;
use anyhow::Result;

pub trait ProtocolParser: Send {
    fn handle(&mut self, event: &SseEvent, deltas: &mut Vec<ModelDelta>) -> Result<()>;
    fn finish(self: Box<Self>) -> Result<AssistantRecord>;
}
