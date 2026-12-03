use super::{ToolContext, parse_args, schema};
use crate::model::{Part, ToolCall, ToolDef};
use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
struct Args {
    action: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    rationale: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    relation: Option<String>,
    #[serde(default)]
    depends_on: Vec<String>,
    #[serde(default)]
    supports: Option<bool>,
    #[serde(default)]
    evidence_kind: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    priority: Option<f64>,
    #[serde(default)]
    conditions: Vec<String>,
    #[serde(default)]
    verification_plan: Option<String>,
    #[serde(default)]
    verdict: Option<String>,
    #[serde(default)]
    risk: Option<String>,
    #[serde(default)]
    parent: Option<String>,
}

pub fn definition() -> ToolDef {
    ToolDef {
        name: "Graph".to_string(),
        description: "Record, verify and query the experimental proposition graph. Propose propositions with explicit conditions and a verification plan; verify them with source/log/test evidence; unknown requires a risk. Semantic nodes are candidates, not facts; only validated source/log/test evidence can mark supported/refuted. Dependants of a refuted premise become invalid. Use this before and after code exploration so later turns receive related propositions and unverified conditions.".to_string(),
        parameters: schema(
            json!({
                "action": {
                    "type": "string",
                    "enum": ["propose", "verify", "perturb", "add_node", "add_edge", "evidence", "refute", "invalidate", "pause", "resume", "query", "list"]
                },
                "id": {"type": "string", "description": "Target node/edge id for verify/evidence/refute/invalidate/pause/resume."},
                "text": {"type": "string", "description": "Proposition/node text for propose/add_node."},
                "kind": {"type": "string", "description": "concept|behavior|claim|proposition|file|symbol|observation|risk"},
                "status": {"type": "string", "description": "hypothesis|supported|refuted|unknown|paused"},
                "source": {"type": "string", "description": "Objective pointer, e.g. src/model/client.rs:42 or tool:<call id>."},
                "rationale": {"type": "string"},
                "summary": {"type": "string"},
                "from": {"type": "string"},
                "to": {"type": "string"},
                "relation": {"type": "string", "description": "Model-chosen relation name, e.g. calls, depends_on, contradicts, explains."},
                "depends_on": {"type": "array", "items": {"type": "string"}},
                "supports": {"type": "boolean", "description": "true if evidence supports the target, false if it refutes it."},
                "evidence_kind": {"type": "string", "enum": ["source", "log", "test", "reasoning"]},
                "reason": {"type": "string"},
                "query": {"type": "string"},
                "limit": {"type": "integer"},
                "priority": {"type": "number", "description": "Optional 0-100 exploration hint."},
                "conditions": {"type": "array", "items": {"type": "string"}, "description": "Changed conditions/perturbations for a proposition."},
                "verification_plan": {"type": "string", "description": "How to verify: source lines, test command, log probe."},
                "verdict": {"type": "string", "enum": ["supported", "refuted", "unknown"]},
                "risk": {"type": "string", "description": "Required for unknown: missing evidence, impact, next check."},
                "parent": {"type": "string", "description": "Parent proposition id for perturb."}
            }),
            &["action"],
        ),
    }
}

pub async fn run(call: &ToolCall, ctx: &ToolContext) -> Result<Vec<Part>> {
    let args: Args = parse_args(call)?;
    let Some(semantic) = &ctx.semantic else {
        bail!("语义图谱未启用");
    };
    let mut graph = semantic
        .lock()
        .map_err(|_| anyhow::anyhow!("语义图谱锁已损坏"))?;

    let action = args.action.trim().to_lowercase();
    let output: Value = match action.as_str() {
        "propose" => {
            let text = args.text.unwrap_or_default();
            let plan = args.verification_plan.unwrap_or_default();
            let (node, duplicate, message) = graph
                .propose(
                    &text,
                    args.conditions,
                    &plan,
                    &args.depends_on,
                    args.source,
                    args.rationale.as_deref().unwrap_or(""),
                )
                .map_err(|e| anyhow::anyhow!(e))?;
            json!({"ok": true, "id": node.id, "status": node.status, "duplicate": duplicate, "message": message, "priority": node.priority})
        }
        "verify" => {
            let target = args.id.unwrap_or_default();
            let verdict = args.verdict.unwrap_or_else(|| "unknown".to_string());
            let kind = args.evidence_kind.unwrap_or_else(|| "reasoning".to_string());
            let source = args.source.unwrap_or_default();
            let (status, evidence_id, source_valid) = graph
                .verify(
                    &target,
                    &verdict,
                    &kind,
                    &source,
                    args.summary.as_deref().unwrap_or(""),
                    args.risk.as_deref().unwrap_or(""),
                )
                .map_err(|e| anyhow::anyhow!(e))?;
            json!({"ok": true, "target": target, "status": status, "evidence": evidence_id, "source_valid": source_valid})
        }
        "perturb" => {
            let target = args
                .parent
                .clone()
                .or_else(|| args.id.clone())
                .unwrap_or_default();
            let condition = args
                .conditions
                .first()
                .cloned()
                .or_else(|| args.reason.clone())
                .unwrap_or_default();
            let (node, duplicate) = graph
                .perturb(
                    &target,
                    &condition,
                    args.rationale.as_deref().unwrap_or(""),
                )
                .map_err(|e| anyhow::anyhow!(e))?;
            json!({"ok": true, "id": node.id, "parent": target, "status": node.status, "duplicate": duplicate, "conditions": node.conditions})
        }
        "pause" => {
            let target = args.id.unwrap_or_default();
            graph
                .pause(&target, args.reason.as_deref().unwrap_or("budget/risk"))
                .map_err(|e| anyhow::anyhow!(e))?;
            json!({"ok": true, "target": target, "status": "paused"})
        }
        "resume" => {
            let target = args.id.unwrap_or_default();
            graph
                .resume(&target)
                .map_err(|e| anyhow::anyhow!(e))?;
            json!({"ok": true, "target": target, "status": "hypothesis"})
        }
        "add_node" => {
            let text = args.text.unwrap_or_default();
            let kind = args.kind.unwrap_or_else(|| "concept".to_string());
            let status = args.status.unwrap_or_default();
            let (node, duplicate) = graph
                .add_node(
                    &text,
                    &kind,
                    &status,
                    args.source,
                    args.rationale.as_deref().unwrap_or(""),
                    &args.depends_on,
                    args.priority.unwrap_or(0.0),
                    args.conditions,
                    args.verification_plan.as_deref().unwrap_or(""),
                )
                .map_err(|e| anyhow::anyhow!(e))?;
            json!({"ok": true, "id": node.id, "status": node.status, "duplicate": duplicate})
        }
        "add_edge" => {
            let from = args.from.unwrap_or_default();
            let to = args.to.unwrap_or_default();
            let relation = args.relation.unwrap_or_default();
            let (edge, duplicate) = graph
                .add_edge(
                    &from,
                    &to,
                    &relation,
                    args.status.as_deref().unwrap_or("hypothesis"),
                    args.rationale.as_deref().unwrap_or(""),
                    args.source,
                    &args.depends_on,
                    args.priority.unwrap_or(0.0),
                )
                .map_err(|e| anyhow::anyhow!(e))?;
            json!({"ok": true, "id": edge.id, "status": edge.status, "duplicate": duplicate})
        }
        "evidence" => {
            let target = args.id.unwrap_or_default();
            let kind = args.evidence_kind.unwrap_or_else(|| "reasoning".to_string());
            let source = args.source.unwrap_or_default();
            let (status, evidence_id, source_valid) = graph
                .add_evidence(
                    &target,
                    &kind,
                    &source,
                    args.summary.as_deref().unwrap_or(""),
                    args.supports.unwrap_or(true),
                )
                .map_err(|e| anyhow::anyhow!(e))?;
            json!({"ok": true, "target": target, "evidence": evidence_id, "status": status, "source_valid": source_valid})
        }
        "refute" => {
            let target = args.id.unwrap_or_default();
            let source = args.source.unwrap_or_default();
            let summary = args.summary.as_deref().unwrap_or(args.reason.as_deref().unwrap_or(""));
            if source.trim().is_empty() {
                let affected = graph
                    .invalidate(&target, summary)
                    .map_err(|e| anyhow::anyhow!(e))?;
                json!({"ok": true, "target": target, "status": "invalidated", "affected": affected})
            } else {
                let (status, evidence_id, source_valid) = graph
                    .add_evidence(&target, "source", &source, summary, false)
                    .map_err(|e| anyhow::anyhow!(e))?;
                json!({"ok": true, "target": target, "evidence": evidence_id, "status": status, "source_valid": source_valid})
            }
        }
        "invalidate" => {
            let target = args.id.unwrap_or_default();
            let affected = graph
                .invalidate(&target, args.reason.as_deref().unwrap_or("模型请求失效"))
                .map_err(|e| anyhow::anyhow!(e))?;
            json!({"ok": true, "target": target, "affected": affected})
        }
        "query" => {
            let query = args.query.unwrap_or_default();
            let limit = args.limit.unwrap_or(8);
            json!({"ok": true, "result": graph.query(&query, limit)})
        }
        "list" => json!({"ok": true, "result": graph.list()}),
        other => bail!("未知 Graph action `{other}`"),
    };
    Ok(vec![Part::text(
        serde_json::to_string(&output).unwrap_or_else(|_| "{}".to_string()),
    )])
}
