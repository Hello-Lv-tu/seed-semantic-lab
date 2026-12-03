use crate::model::Usage;
use serde_json::Value;

fn u64_field(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

pub fn openai_chat(v: &Value) -> Usage {
    if !v.is_object() {
        return Usage::default();
    }
    let input = u64_field(v, "prompt_tokens").max(u64_field(v, "input_tokens"));
    let output = u64_field(v, "completion_tokens").max(u64_field(v, "output_tokens"));
    let cached = v
        .pointer("/prompt_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| u64_field(v, "prompt_cache_hit_tokens"));
    let reasoning = v
        .pointer("/completion_tokens_details/reasoning_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total = u64_field(v, "total_tokens");
    Usage {
        input_tokens: input,
        output_tokens: output,
        cached_tokens: cached,
        cache_write_tokens: 0,
        reasoning_tokens: reasoning,
        total_tokens: if total > 0 { total } else { input + output },
        reported: true,
    }
}

pub fn openai_responses(v: &Value) -> Usage {
    if !v.is_object() {
        return Usage::default();
    }
    let input = u64_field(v, "input_tokens");
    let output = u64_field(v, "output_tokens");
    let cached = v
        .pointer("/input_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let reasoning = v
        .pointer("/output_tokens_details/reasoning_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total = u64_field(v, "total_tokens");
    Usage {
        input_tokens: input,
        output_tokens: output,
        cached_tokens: cached,
        cache_write_tokens: 0,
        reasoning_tokens: reasoning,
        total_tokens: if total > 0 { total } else { input + output },
        reported: true,
    }
}
