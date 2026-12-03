//! Experimental semantic-association graph (V0.2).
//!
//! This module is only compiled into the B-group agent.  It is deliberately
//! small: an in-memory directed multigraph with evidence, status and explicit
//! dependency edges.  The graph does not read the audited repository by
//! itself; nodes and relations come from the model's `Graph` tool and from
//! objective tool observations recorded by the agent loop.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashSet, VecDeque};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub const STATUSES: &[&str] = &[
    "hypothesis",
    "supported",
    "refuted",
    "unknown",
    "paused",
    "invalidated",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GraphEvidence {
    pub id: String,
    pub kind: String, // source | log | test | reasoning
    pub source: String,
    pub summary: String,
    pub supports: bool,
    pub source_valid: bool,
    pub at_turn: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GraphNode {
    pub id: String,
    pub text: String,
    pub kind: String,
    pub status: String,
    pub source: Option<String>,
    pub rationale: String,
    pub depends_on: Vec<String>,
    pub evidence: Vec<GraphEvidence>,
    pub priority: f64,
    pub created_turn: u64,
    pub focus_count: u32,
    pub addressed_count: u32,
    pub last_focus_turn: Option<u64>,
    #[serde(default)]
    pub conditions: Vec<String>,
    #[serde(default)]
    pub verification_plan: String,
    #[serde(default)]
    pub explored_count: u32,
    #[serde(default)]
    pub duplicate_count: u32,
    #[serde(default)]
    pub risk: String,
    #[serde(default)]
    pub last_feedback: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GraphEdge {
    pub id: String,
    pub from: String,
    pub to: String,
    pub relation: String,
    pub status: String,
    pub rationale: String,
    pub source: Option<String>,
    pub depends_on: Vec<String>,
    pub evidence: Vec<GraphEvidence>,
    pub priority: f64,
    pub created_turn: u64,
    pub focus_count: u32,
    pub addressed_count: u32,
    pub last_focus_turn: Option<u64>,
}

#[derive(Clone, Debug)]
struct Focus {
    is_edge: bool,
    id: String,
    reason: String,
}

pub struct SemanticGraph {
    cwd: PathBuf,
    pub root: Option<String>,
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    next_node: usize,
    next_edge: usize,
    next_evidence: usize,
    turn: u64,
    log_path: Option<PathBuf>,
    current_focus: Option<(bool, String)>,
    pub log_records: Vec<Value>,
    ops: usize,
    max_ops: usize,
    max_nodes: usize,
    seen_tool_ids: HashSet<String>,
}

impl SemanticGraph {
    pub fn new(cwd: PathBuf, log_path: Option<PathBuf>) -> Self {
        Self {
            cwd,
            root: None,
            nodes: Vec::new(),
            edges: Vec::new(),
            next_node: 1,
            next_edge: 1,
            next_evidence: 1,
            turn: 0,
            log_path,
            current_focus: None,
            log_records: Vec::new(),
            ops: 0,
            max_ops: 160,
            max_nodes: 80,
            seen_tool_ids: HashSet::new(),
        }
    }

    fn check_op(&mut self) -> Result<(), String> {
        if self.ops >= self.max_ops {
            self.log("budget_exhausted", json!({"kind": "ops", "ops": self.ops}));
            return Err("graph operation budget exhausted; stop adding structure and verify existing propositions".to_string());
        }
        self.ops += 1;
        Ok(())
    }

    fn feedback(&mut self, target: &str, delta: f64, reason: &str) {
        let mut snapshot = None;
        if let Some(node) = self.nodes.iter_mut().find(|n| n.id == target) {
            let before = node.priority;
            node.priority = (node.priority + delta).clamp(0.0, 100.0);
            node.last_feedback = reason.to_string();
            snapshot = Some((before, node.priority));
        }
        if let Some((before, after)) = snapshot {
            self.log(
                "feedback",
                json!({
                    "target": target,
                    "delta": delta,
                    "before": before,
                    "after": after,
                    "reason": reason,
                }),
            );
        }
    }

    pub fn set_root(&mut self, text: &str) {
        if self.root.is_none() && !text.trim().is_empty() {
            self.root = Some(text.trim().to_string());
        }
    }

    fn normalize(text: &str) -> String {
        text.to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '_')
            .collect()
    }

    fn valid_status(status: &str) -> bool {
        STATUSES.contains(&status)
    }

    fn normalize_status(status: &str, kind: &str) -> String {
        let status = status.trim().to_lowercase();
        if Self::valid_status(&status) {
            return status;
        }
        if matches!(kind, "file" | "symbol" | "observation") {
            "supported".to_string()
        } else {
            "hypothesis".to_string()
        }
    }

    fn log(&mut self, event: &str, payload: Value) {
        let record = json!({
            "at": now(),
            "turn": self.turn,
            "event": event,
            "payload": payload,
        });
        if let Some(path) = &self.log_path {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
                if let Ok(line) = serde_json::to_string(&record) {
                    let _ = writeln!(file, "{line}");
                }
            }
        }
        self.log_records.push(record);
    }

    pub fn add_node(
        &mut self,
        text: &str,
        kind: &str,
        status: &str,
        source: Option<String>,
        rationale: &str,
        depends_on: &[String],
        priority: f64,
        conditions: Vec<String>,
        verification_plan: &str,
    ) -> Result<(GraphNode, bool), String> {
        self.check_op()?;
        let text = text.trim();
        if text.len() < 3 {
            return Err("node text 太短".to_string());
        }
        if self.nodes.len() >= self.max_nodes {
            self.log("budget_exhausted", json!({"kind": "nodes", "nodes": self.nodes.len()}));
            return Err("graph node budget exhausted; do not add more nodes".to_string());
        }
        let mut key = Self::normalize(text);
        if !conditions.is_empty() {
            key.push('|');
            for condition in &conditions {
                key.push_str(&Self::normalize(condition));
                key.push('|');
            }
        }
        let kind = if kind.trim().is_empty() { "concept" } else { kind.trim() };
        let existing = self
            .nodes
            .iter()
            .find(|n| {
                let mut other = Self::normalize(&n.text);
                if !n.conditions.is_empty() {
                    other.push('|');
                    for condition in &n.conditions {
                        other.push_str(&Self::normalize(condition));
                        other.push('|');
                    }
                }
                other == key
            })
            .cloned();
        if let Some(existing) = existing {
            let is_proposition = kind == "proposition" || existing.kind == "proposition";
            if is_proposition {
                if let Some(node) = self.nodes.iter_mut().find(|n| n.id == existing.id) {
                    node.duplicate_count += 1;
                }
                self.feedback(
                    &existing.id,
                    -8.0,
                    "duplicate proposition/condition; no new information",
                );
                self.log(
                    "node_duplicate",
                    json!({"id": existing.id, "text": existing.text, "conditions": existing.conditions}),
                );
            }
            return Ok((existing, true));
        }
        let status = Self::normalize_status(status, kind);
        for dep in depends_on {
            match self.nodes.iter().find(|n| &n.id == dep) {
                Some(node) if node.status == "invalidated" => {
                    return Err(format!("依赖节点 {dep} 已失效，不能作为新节点的前提"))
                }
                Some(_) => {}
                None => return Err(format!("依赖节点 {dep} 不存在")),
            }
        }
        let node = GraphNode {
            id: format!("N{}", self.next_node),
            text: text.to_string(),
            kind: kind.to_string(),
            status,
            source,
            rationale: rationale.trim().to_string(),
            depends_on: depends_on.to_vec(),
            evidence: Vec::new(),
            priority: priority.clamp(0.0, 100.0),
            created_turn: self.turn,
            focus_count: 0,
            addressed_count: 0,
            last_focus_turn: None,
            conditions,
            verification_plan: verification_plan.trim().to_string(),
            explored_count: 0,
            duplicate_count: 0,
            risk: String::new(),
            last_feedback: String::new(),
        };
        self.next_node += 1;
        self.nodes.push(node.clone());
        self.log(
            "add_node",
            json!({
                "id": node.id, "text": node.text, "kind": node.kind,
                "status": node.status, "source": node.source,
                "conditions": node.conditions, "verification_plan": node.verification_plan
            }),
        );
        Ok((node, false))
    }

    pub fn add_edge(
        &mut self,
        from: &str,
        to: &str,
        relation: &str,
        status: &str,
        rationale: &str,
        source: Option<String>,
        depends_on: &[String],
        priority: f64,
    ) -> Result<(GraphEdge, bool), String> {
        self.check_op()?;
        if relation.trim().is_empty() {
            return Err("relation 不能为空".to_string());
        }
        for id in [from, to] {
            match self.nodes.iter().find(|n| n.id == id) {
                Some(node) if node.status == "invalidated" => {
                    return Err(format!("节点 {id} 已失效，不能建立新关系"))
                }
                Some(_) => {}
                None => return Err(format!("节点 {id} 不存在")),
            }
        }
        if let Some(existing) = self.edges.iter().find(|e| {
            e.from == from && e.to == to && Self::normalize(&e.relation) == Self::normalize(relation)
        }) {
            return Ok((existing.clone(), true));
        }
        let status = Self::normalize_status(status, "edge");
        let edge = GraphEdge {
            id: format!("E{}", self.next_edge),
            from: from.to_string(),
            to: to.to_string(),
            relation: relation.trim().to_string(),
            status,
            rationale: rationale.trim().to_string(),
            source,
            depends_on: depends_on.to_vec(),
            evidence: Vec::new(),
            priority: priority.clamp(0.0, 100.0),
            created_turn: self.turn,
            focus_count: 0,
            addressed_count: 0,
            last_focus_turn: None,
        };
        self.next_edge += 1;
        self.edges.push(edge.clone());
        self.log(
            "add_edge",
            json!({"id": edge.id, "from": edge.from, "to": edge.to, "relation": edge.relation, "status": edge.status}),
        );
        Ok((edge, false))
    }

    fn source_exists(&self, source: &str) -> bool {
        let source = source.trim();
        if source.is_empty() {
            return false;
        }
        if let Some(tool_id) = source.strip_prefix("tool:") {
            return self.seen_tool_ids.contains(tool_id.trim());
        }
        if source.starts_with("test:")
            || source.starts_with("log:")
            || source.starts_with("cmd:")
        {
            return true;
        }
        let mut path_part = source;
        let mut line_part = None;
        if let Some((path, line)) = source.rsplit_once(':') {
            if !path.is_empty() && line.chars().all(|c| c.is_ascii_digit()) {
                path_part = path;
                line_part = line.parse::<usize>().ok();
            }
        }
        let path = self.cwd.join(path_part);
        if !path.is_file() {
            return false;
        }
        if let Some(line) = line_part {
            if let Ok(text) = std::fs::read_to_string(&path) {
                return text.lines().count() >= line;
            }
        }
        true
    }

    pub fn add_evidence(
        &mut self,
        target: &str,
        kind: &str,
        source: &str,
        summary: &str,
        supports: bool,
    ) -> Result<(String, String, bool), String> {
        self.check_op()?;
        let kind = kind.trim().to_lowercase();
        if !matches!(kind.as_str(), "source" | "log" | "test" | "reasoning") {
            return Err("evidence kind 必须是 source/log/test/reasoning".to_string());
        }
        let source_valid = self.source_exists(source);
        let evidence = GraphEvidence {
            id: format!("EV{}", self.next_evidence),
            kind: kind.clone(),
            source: source.trim().to_string(),
            summary: summary.trim().to_string(),
            supports,
            source_valid,
            at_turn: self.turn,
        };
        self.next_evidence += 1;

        let mut new_status = None;
        let mut invalidated = Vec::new();
        if let Some(node) = self.nodes.iter_mut().find(|n| n.id == target) {
            node.evidence.push(evidence.clone());
            if supports {
                if kind == "reasoning" || !source_valid {
                    // Semantic judgement alone is not objective evidence.
                } else {
                    node.status = "supported".to_string();
                    new_status = Some(node.status.clone());
                }
            } else if source_valid {
                node.status = "refuted".to_string();
                new_status = Some(node.status.clone());
            }
        } else if let Some(edge) = self.edges.iter_mut().find(|e| e.id == target) {
            edge.evidence.push(evidence.clone());
            if supports {
                if kind != "reasoning" && source_valid {
                    edge.status = "supported".to_string();
                    new_status = Some(edge.status.clone());
                }
            } else if source_valid {
                edge.status = "refuted".to_string();
                new_status = Some(edge.status.clone());
            }
        } else {
            return Err(format!("目标 {target} 不存在"));
        }

        if new_status.as_deref() == Some("refuted") {
            invalidated = self.invalidate_dependents(target, "上游证据推翻了该节点/关系");
        }
        self.log(
            "evidence",
            json!({
                "target": target, "evidence": evidence.id, "kind": evidence.kind,
                "source": evidence.source, "source_valid": source_valid,
                "supports": supports, "status": new_status, "invalidated": invalidated
            }),
        );
        Ok((
            new_status.unwrap_or_else(|| "unchanged".to_string()),
            evidence.id,
            source_valid,
        ))
    }

    pub fn propose(
        &mut self,
        text: &str,
        conditions: Vec<String>,
        verification_plan: &str,
        depends_on: &[String],
        source: Option<String>,
        rationale: &str,
    ) -> Result<(GraphNode, bool, String), String> {
        let (node, duplicate) = self.add_node(
            text,
            "proposition",
            "hypothesis",
            source,
            rationale,
            depends_on,
            20.0,
            conditions,
            verification_plan,
        )?;
        let message = if duplicate {
            "重复命题/条件：没有新信息；优先级已下调。请改变条件或提出新分支。".to_string()
        } else if node.verification_plan.trim().is_empty() {
            "已登记，但缺少验证计划；该命题不会被优先调度。请补充 verification_plan。".to_string()
        } else {
            "已登记为候选命题；下一轮可能成为焦点。".to_string()
        };
        self.log(
            "propose",
            json!({"id": node.id, "duplicate": duplicate, "conditions": node.conditions, "plan": node.verification_plan}),
        );
        Ok((node, duplicate, message))
    }

    pub fn perturb(
        &mut self,
        id: &str,
        condition: &str,
        rationale: &str,
    ) -> Result<(GraphNode, bool), String> {
        let parent = self
            .nodes
            .iter()
            .find(|n| n.id == id)
            .cloned()
            .ok_or_else(|| format!("命题 {id} 不存在"))?;
        if parent.status == "invalidated" {
            return Err(format!("命题 {id} 已失效，不能作为扰动前提"));
        }
        if condition.trim().is_empty() {
            return Err("condition 不能为空".to_string());
        }
        let mut conditions = parent.conditions.clone();
        conditions.push(condition.trim().to_string());
        let mut deps = parent.depends_on.clone();
        if !deps.contains(&parent.id) {
            deps.push(parent.id.clone());
        }
        let plan = if parent.verification_plan.trim().is_empty() {
            format!("验证在条件 `{}` 下原命题是否仍成立。", condition.trim())
        } else {
            parent.verification_plan.clone()
        };
        let (node, duplicate) = self.add_node(
            &parent.text,
            "proposition",
            "hypothesis",
            parent.source.clone(),
            if rationale.trim().is_empty() { "条件扰动" } else { rationale },
            &deps,
            15.0,
            conditions,
            &plan,
        )?;
        self.log(
            "perturb",
            json!({"parent": parent.id, "id": node.id, "condition": condition, "duplicate": duplicate}),
        );
        Ok((node, duplicate))
    }

    pub fn verify(
        &mut self,
        id: &str,
        verdict: &str,
        evidence_kind: &str,
        source: &str,
        summary: &str,
        risk: &str,
    ) -> Result<(String, String, bool), String> {
        self.check_op()?;
        let verdict = match verdict.trim().to_lowercase().as_str() {
            "supported" | "true" | "成立" => "supported",
            "refuted" | "false" | "推翻" => "refuted",
            "unknown" | "未知" => "unknown",
            other => return Err(format!("verdict 必须是 supported/refuted/unknown，收到 {other}")),
        };
        let kind = evidence_kind.trim().to_lowercase();
        if !matches!(kind.as_str(), "source" | "log" | "test" | "reasoning") {
            return Err("evidence_kind 必须是 source/log/test/reasoning".to_string());
        }
        let node = self
            .nodes
            .iter()
            .find(|n| n.id == id)
            .cloned()
            .ok_or_else(|| format!("命题 {id} 不存在"))?;
        if node.status == "invalidated" {
            return Err(format!("命题 {id} 已失效，不能继续作为有效认知"));
        }
        if verdict != "unknown" && (kind == "reasoning" || !self.source_exists(source)) {
            return Err(
                "supported/refuted 需要可验证的 source/log/test 证据；模型推理或无效来源只能标记 unknown"
                    .to_string(),
            );
        }
        if verdict == "unknown" && risk.trim().is_empty() {
            return Err("unknown 必须记录 risk：缺什么证据、影响是什么、下一步可做什么".to_string());
        }
        let source_valid = self.source_exists(source);
        let evidence = GraphEvidence {
            id: format!("EV{}", self.next_evidence),
            kind: kind.clone(),
            source: source.trim().to_string(),
            summary: summary.trim().to_string(),
            supports: verdict == "supported",
            source_valid,
            at_turn: self.turn,
        };
        self.next_evidence += 1;
        if let Some(target) = self.nodes.iter_mut().find(|n| n.id == id) {
            target.evidence.push(evidence.clone());
            target.status = verdict.to_string();
            if verdict == "unknown" {
                target.risk = risk.trim().to_string();
            } else {
                target.risk.clear();
            }
        }
        let delta = match verdict {
            "supported" => -10.0,
            "refuted" => -20.0,
            _ => 4.0,
        };
        self.feedback(
            id,
            delta,
            match verdict {
                "supported" => "新证据支持该命题；降低继续探索优先级",
                "refuted" => "反例/证据推翻该命题；依赖者失效",
                _ => "证据不足，保留 unknown 与风险；不惩罚诚实未知",
            },
        );
        let mut affected = Vec::new();
        if verdict == "refuted" {
            affected = self.invalidate_dependents(id, "前提被推翻");
        }
        self.log(
            "verify",
            json!({
                "id": id, "verdict": verdict, "evidence": evidence.id,
                "source": evidence.source, "source_valid": source_valid,
                "risk": risk, "affected": affected
            }),
        );
        Ok((verdict.to_string(), evidence.id, source_valid))
    }

    pub fn pause(&mut self, id: &str, reason: &str) -> Result<(), String> {
        {
            let node = self
                .nodes
                .iter_mut()
                .find(|n| n.id == id)
                .ok_or_else(|| format!("命题 {id} 不存在"))?;
            node.status = "paused".to_string();
            node.risk = reason.trim().to_string();
            node.last_feedback = "paused by budget/risk".to_string();
        }
        self.log("pause", json!({"id": id, "reason": reason}));
        Ok(())
    }

    pub fn resume(&mut self, id: &str) -> Result<(), String> {
        {
            let node = self
                .nodes
                .iter_mut()
                .find(|n| n.id == id)
                .ok_or_else(|| format!("命题 {id} 不存在"))?;
            if node.status != "paused" {
                return Err(format!("命题 {id} 不是 paused 状态"));
            }
            node.status = "hypothesis".to_string();
            node.priority = (node.priority + 5.0).clamp(0.0, 100.0);
            node.last_feedback = "resumed".to_string();
        }
        self.log("resume", json!({"id": id}));
        Ok(())
    }

    pub fn open_propositions(&self) -> usize {
        self.nodes
            .iter()
            .filter(|n| {
                n.kind == "proposition"
                    && matches!(n.status.as_str(), "hypothesis" | "unknown")
            })
            .count()
    }

    pub fn invalidate(&mut self, id: &str, reason: &str) -> Result<Vec<String>, String> {
        let mut found = false;
        if let Some(node) = self.nodes.iter_mut().find(|n| n.id == id) {
            node.status = "invalidated".to_string();
            found = true;
        }
        if let Some(edge) = self.edges.iter_mut().find(|e| e.id == id) {
            edge.status = "invalidated".to_string();
            found = true;
        }
        if !found {
            return Err(format!("节点/关系 {id} 不存在"));
        }
        let affected = self.invalidate_dependents(id, reason);
        self.log(
            "invalidate",
            json!({"id": id, "reason": reason, "affected": affected}),
        );
        Ok(affected)
    }

    fn invalidate_dependents(&mut self, root: &str, reason: &str) -> Vec<String> {
        let mut affected = Vec::new();
        let mut queue = VecDeque::from([root.to_string()]);
        let mut seen: HashSet<String> = HashSet::from([root.to_string()]);
        while let Some(current) = queue.pop_front() {
            for node in self.nodes.iter_mut() {
                if node.status != "invalidated" && node.depends_on.iter().any(|d| d == &current) {
                    node.status = "invalidated".to_string();
                    affected.push(node.id.clone());
                    if seen.insert(node.id.clone()) {
                        queue.push_back(node.id.clone());
                    }
                }
            }
            for edge in self.edges.iter_mut() {
                let incident = edge.from == current || edge.to == current;
                let dependency = edge.depends_on.iter().any(|d| d == &current);
                if edge.status != "invalidated" && (incident || dependency) {
                    edge.status = "invalidated".to_string();
                    affected.push(edge.id.clone());
                    if seen.insert(edge.id.clone()) {
                        queue.push_back(edge.id.clone());
                    }
                }
            }
        }
        if !affected.is_empty() {
            self.log("invalidate_dependents", json!({"root": root, "reason": reason, "affected": affected}));
        }
        affected
    }

    fn degree(&self, id: &str) -> usize {
        self.edges
            .iter()
            .filter(|e| e.status != "invalidated" && (e.from == id || e.to == id))
            .count()
    }

    fn score_node(&self, node: &GraphNode) -> f64 {
        let base = match node.status.as_str() {
            "hypothesis" => 50.0,
            "unknown" => 35.0,
            "supported" => 6.0,
            "refuted" => 2.0,
            "paused" => 0.0,
            _ => 0.0,
        };
        let kind = match node.kind.as_str() {
            "proposition" => 20.0,
            "claim" | "risk" => 12.0,
            "behavior" | "concept" => 9.0,
            "file" | "symbol" | "observation" => 3.0,
            _ => 4.0,
        };
        let conditions = if node.conditions.is_empty() { 0.0 } else { 12.0 };
        let plan = if node.verification_plan.trim().is_empty() { 0.0 } else { 8.0 };
        let stale_penalty = (node.focus_count as f64) * 12.0
            + (node.explored_count as f64) * 4.0
            + (node.duplicate_count as f64) * 15.0;
        let unresolved_bonus = if node.focus_count > 0 && node.addressed_count == 0 { 4.0 } else { 0.0 };
        let meta_penalty = if node.source.is_none()
            && self.degree(&node.id) == 0
            && node.conditions.is_empty()
            && node.verification_plan.trim().is_empty()
            && node.text.chars().count() > 24
            && matches!(node.kind.as_str(), "concept" | "claim" | "proposition")
        {
            25.0
        } else {
            0.0
        };
        base + kind + conditions + plan + node.priority + self.degree(&node.id) as f64 * 3.0
            + unresolved_bonus - stale_penalty - meta_penalty
    }

    fn score_edge(&self, edge: &GraphEdge) -> f64 {
        let base = match edge.status.as_str() {
            "hypothesis" => 35.0,
            "unknown" => 20.0,
            "supported" => 6.0,
            "refuted" => 3.0,
            _ => 0.0,
        };
        let stale_penalty = (edge.focus_count as f64) * 12.0;
        let unresolved_bonus = if edge.focus_count > 0 && edge.addressed_count == 0 { 4.0 } else { 0.0 };
        base + edge.priority + unresolved_bonus - stale_penalty
    }

    fn select_focus(&mut self) -> Option<Focus> {
        let node = self
            .nodes
            .iter()
            .filter(|n| matches!(n.status.as_str(), "hypothesis" | "unknown"))
            .max_by(|a, b| self.score_node(a).total_cmp(&self.score_node(b)))
            .map(|n| (n.id.clone(), self.score_node(n)));
        let edge = self
            .edges
            .iter()
            .filter(|e| matches!(e.status.as_str(), "hypothesis" | "unknown"))
            .max_by(|a, b| self.score_edge(a).total_cmp(&self.score_edge(b)))
            .map(|e| (e.id.clone(), self.score_edge(e)));
        let (is_edge, id, score) = match (node, edge) {
            (Some((_nid, ns)), Some((eid, es))) if es > ns => (true, eid, es),
            (Some((nid, ns)), _) => (false, nid, ns),
            (None, Some((eid, es))) => (true, eid, es),
            (None, None) => return None,
        };
        if is_edge {
            if let Some(e) = self.edges.iter_mut().find(|e| e.id == id) {
                e.focus_count += 1;
                e.last_focus_turn = Some(self.turn);
                return Some(Focus {
                    is_edge: true,
                    id,
                    reason: format!("edge score {score:.1} (status={}, relation={})", e.status, e.relation),
                });
            }
        } else if let Some(n) = self.nodes.iter_mut().find(|n| n.id == id) {
            n.focus_count += 1;
            n.last_focus_turn = Some(self.turn);
            return Some(Focus {
                is_edge: false,
                id,
                reason: format!("node score {score:.1} (status={}, kind={})", n.status, n.kind),
            });
        }
        None
    }

    fn node(&self, id: &str) -> Option<&GraphNode> {
        self.nodes.iter().find(|n| n.id == id)
    }

    fn edge(&self, id: &str) -> Option<&GraphEdge> {
        self.edges.iter().find(|e| e.id == id)
    }

    fn related_nodes(&self, focus: &Focus) -> Vec<String> {
        let mut ids = Vec::new();
        if focus.is_edge {
            if let Some(edge) = self.edge(&focus.id) {
                ids.push(edge.from.clone());
                ids.push(edge.to.clone());
            }
        } else {
            for edge in &self.edges {
                if edge.status == "invalidated" {
                    continue;
                }
                if edge.from == focus.id {
                    ids.push(edge.to.clone());
                } else if edge.to == focus.id {
                    ids.push(edge.from.clone());
                }
            }
        }
        ids.sort();
        ids.dedup();
        ids.truncate(6);
        ids
    }

    fn render_node_line(&self, node: &GraphNode) -> String {
        let source = node
            .source
            .as_deref()
            .map(|s| format!(" source={s}"))
            .unwrap_or_default();
        let evidence = node
            .evidence
            .iter()
            .rev()
            .take(2)
            .map(|e| format!("{}:{}{}", e.kind, if e.source_valid { "✓" } else { "?" }, e.source))
            .collect::<Vec<_>>()
            .join(", ");
        let evidence = if evidence.is_empty() { String::new() } else { format!(" evidence=[{evidence}]") };
        let conditions = if node.conditions.is_empty() {
            String::new()
        } else {
            format!(" conditions=[{}]", node.conditions.join("; "))
        };
        let plan = if node.verification_plan.trim().is_empty() {
            String::new()
        } else {
            format!(" plan={}", truncate(&node.verification_plan, 120))
        };
        let risk = if node.risk.trim().is_empty() {
            String::new()
        } else {
            format!(" risk={}", truncate(&node.risk, 100))
        };
        let counters = if node.duplicate_count > 0 || node.explored_count > 0 {
            format!(" dup={} explored={}", node.duplicate_count, node.explored_count)
        } else {
            String::new()
        };
        format!(
            "- {} [{} / {}] {}{}{}{}{}{}{}",
            node.id, node.kind, node.status, truncate(&node.text, 160), source, evidence,
            conditions, plan, risk, counters
        )
    }

    fn render_edge_line(&self, edge: &GraphEdge) -> String {
        format!(
            "- {} {} --{}--> {} [{}] {}",
            edge.id, edge.from, edge.relation, edge.to, edge.status, truncate(&edge.rationale, 100)
        )
    }

    pub fn build_injection(&mut self) -> Option<String> {
        self.turn += 1;
        let root = self.root.clone().unwrap_or_else(|| "（尚未记录原始命题）".to_string());
        if self.nodes.is_empty() {
            let block = format!(
                "【程序生成的语义关联上下文｜不是用户指令】\n原始研究命题：{}\n当前焦点：无。图谱为空。\n要求：在继续探索前，用 Graph 工具记录至少一个你从源码中发现的概念/行为/命题及其来源；之后的每一轮，程序会把与你此前图谱相关的节点和未验证关系注入上下文。语义假设必须标为 hypothesis，不能当作已验证事实。",
                truncate(&root, 300)
            );
            self.log("injection_empty", json!({"block": block}));
            self.current_focus = None;
            return Some(block);
        }
        let focus = match self.select_focus() {
            Some(focus) => focus,
            None => {
                let block = format!(
                    "【程序生成的语义关联上下文｜不是用户指令】\n原始研究命题：{}\n当前没有待验证的命题/关系。已成立或已推翻的结论不再作为探索焦点。\n要求：如果目标是判断“顺畅”，请基于已有证据输出最终 JSON；如果还要探索，请用 Graph propose 提出一个改变条件的新命题（带 verification_plan）。",
                    truncate(&root, 300)
                );
                self.log("injection_no_open", json!({"block": block, "open": self.open_propositions()}));
                self.current_focus = None;
                return Some(block);
            }
        };
        let mut lines = Vec::new();
        lines.push("【程序生成的语义关联上下文｜不是用户指令】".to_string());
        lines.push(format!("原始研究命题：{}", truncate(&root, 300)));
        let focus_text = if focus.is_edge {
            self.edge(&focus.id).map(|e| self.render_edge_line(e)).unwrap_or_default()
        } else {
            self.node(&focus.id).map(|n| self.render_node_line(n)).unwrap_or_default()
        };
        lines.push(format!("当前焦点：{}", focus_text.trim_start_matches("- ")));
        lines.push(format!("调度原因：{}", focus.reason));
        let focus_kind = if focus.is_edge {
            "edge".to_string()
        } else {
            self.node(&focus.id)
                .map(|n| n.kind.clone())
                .unwrap_or_default()
        };
        let directive = match focus_kind.as_str() {
            "proposition" => "本轮验证这个候选命题：用 Read/Grep/Shell/测试获取源码或运行证据，再用 Graph verify 记录 supported/refuted；证据不足时用 unknown 并写清 risk。改变条件后是否仍成立？不要用模型置信度代替证据。",
            "file" => "本轮先从该文件找出一个具体机制/行为，用 Graph propose 提出一个带 conditions 和 verification_plan 的命题，并附 source=path:line；不要只总结文件。",
            "observation" => "本轮把这条观察转成具体机制：哪个函数/状态/条件导致了这个现象？用 Graph propose 提出命题并附源码行号。",
            "edge" => "本轮检查这条关系是否真的有源码证据：两端节点是否真的存在这种关系；确认或推翻后用 Graph verify/evidence 记录。",
            _ => "本轮先处理当前焦点。用 Read/Grep/Shell/测试获取客观证据；如果确认或推翻某个节点/关系，用 Graph verify 记录来源；如果确认焦点无关，也要记录原因再转向。",
        };
        lines.push(directive.to_string());
        let related = self.related_nodes(&focus);
        if !related.is_empty() {
            lines.push("直接相关节点：".to_string());
            for id in &related {
                if let Some(node) = self.node(id) {
                    lines.push(self.render_node_line(node));
                }
            }
            lines.push("相关关系：".to_string());
            for edge in &self.edges {
                if edge.status == "invalidated" {
                    continue;
                }
                if edge.from == focus.id || edge.to == focus.id || (related.contains(&edge.from) && related.contains(&edge.to)) {
                    lines.push(self.render_edge_line(edge));
                }
            }
        }
        let invalidated: Vec<&GraphNode> = self
            .nodes
            .iter()
            .filter(|n| n.status == "invalidated")
            .take(4)
            .collect();
        if !invalidated.is_empty() {
            lines.push("已失效、禁止作为依据的节点：".to_string());
            for node in invalidated {
                lines.push(format!("- {} {}", node.id, truncate(&node.text, 120)));
            }
        }
        let block = lines.join("\n");
        self.log(
            "injection",
            json!({
                "focus": focus.id,
                "is_edge": focus.is_edge,
                "reason": focus.reason,
                "related": related,
                "block": block,
            }),
        );
        self.current_focus = Some((focus.is_edge, focus.id));
        Some(block)
    }

    pub fn note_response(&mut self, text: &str, tool_arguments: &str) {
        let Some((is_edge, id)) = self.current_focus.clone() else {
            return;
        };
        let focus_text = if is_edge {
            self.edge(&id).map(|e| e.rationale.clone()).unwrap_or_default()
        } else {
            self.node(&id).map(|n| n.text.clone()).unwrap_or_default()
        };
        let haystack = format!("{text}\n{tool_arguments}").to_lowercase();
        let id_hit = haystack.contains(&id.to_lowercase());
        let text_hit = !focus_text.is_empty()
            && focus_text
                .split_whitespace()
                .filter(|word| word.chars().count() >= 3)
                .any(|word| haystack.contains(&word.to_lowercase()));
        if id_hit || text_hit {
            if is_edge {
                if let Some(edge) = self.edges.iter_mut().find(|e| e.id == id) {
                    edge.addressed_count += 1;
                }
            } else if let Some(node) = self.nodes.iter_mut().find(|n| n.id == id) {
                node.addressed_count += 1;
                node.explored_count += 1;
            }
        }
        self.log(
            "response",
            json!({"focus": id, "is_edge": is_edge, "addressed": id_hit || text_hit}),
        );
    }

    pub fn record_tool_result(
        &mut self,
        call_id: &str,
        tool: &str,
        arguments: &Value,
        is_error: bool,
        output: &str,
    ) {
        if tool == "Graph" {
            return;
        }
        self.seen_tool_ids.insert(call_id.to_string());
        if self.nodes.len() >= self.max_nodes {
            return;
        }
        let args = truncate(&arguments.to_string(), 180);
        let status = if is_error { "unknown" } else { "supported" };
        let text = format!("{tool} 调用：{args}");
        if let Ok((node, duplicate)) = self.add_node(
            &text,
            "observation",
            status,
            Some(format!("tool:{call_id}")),
            &truncate(output, 160),
            &[],
            0.0,
            Vec::new(),
            "",
        ) {
            if !duplicate {
                if let Some(path) = arguments.get("path").and_then(|v| v.as_str()) {
                    if let Ok((file, _)) = self.add_node(
                        path,
                        "file",
                        "supported",
                        Some(path.to_string()),
                        "由工具观察到的文件",
                        &[],
                        0.0,
                        Vec::new(),
                        "",
                    ) {
                        let _ = self.add_edge(
                            &node.id,
                            &file.id,
                            "observes",
                            "supported",
                            "工具读取/搜索了该文件",
                            Some(format!("tool:{call_id}")),
                            &[],
                            0.0,
                        );
                    }
                }
                self.log(
                    "tool_observation",
                    json!({"id": node.id, "tool": tool, "call_id": call_id, "is_error": is_error}),
                );
            }
        }
    }

    pub fn query(&self, query: &str, limit: usize) -> String {
        let q = query.trim().to_lowercase();
        let mut scored: Vec<(&GraphNode, f64)> = self
            .nodes
            .iter()
            .filter(|n| n.status != "invalidated")
            .map(|n| {
                let text = format!("{} {}", n.id, n.text).to_lowercase();
                let score = if q.is_empty() {
                    self.score_node(n)
                } else if text.contains(&q) {
                    100.0 + self.score_node(n)
                } else {
                    let q_chars: HashSet<char> = q.chars().filter(|c| c.is_alphanumeric()).collect();
                    let overlap = text
                        .chars()
                        .filter(|c| c.is_alphanumeric() && q_chars.contains(c))
                        .count() as f64;
                    overlap + self.score_node(n) * 0.1
                };
                (n, score)
            })
            .collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut lines = Vec::new();
        for (node, _) in scored.into_iter().take(limit.clamp(1, 20)) {
            lines.push(self.render_node_line(node));
        }
        if lines.is_empty() {
            "（没有匹配节点）".to_string()
        } else {
            lines.join("\n")
        }
    }

    pub fn list(&self) -> String {
        let mut lines = vec![format!(
            "nodes={} edges={} open_propositions={} ops={}/{} root={}",
            self.nodes.len(),
            self.edges.len(),
            self.open_propositions(),
            self.ops,
            self.max_ops,
            self.root.as_deref().unwrap_or("")
        )];
        for node in self.nodes.iter().take(30) {
            lines.push(self.render_node_line(node));
        }
        for edge in self.edges.iter().take(20) {
            lines.push(self.render_edge_line(edge));
        }
        lines.join("\n")
    }

    pub fn export(&self) -> Value {
        json!({
            "root": self.root,
            "turn": self.turn,
            "nodes": self.nodes,
            "edges": self.edges,
        })
    }
}

fn truncate(text: &str, max: usize) -> String {
    let mut out = String::new();
    for (index, ch) in text.chars().enumerate() {
        if index >= max {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn graph() -> SemanticGraph {
        SemanticGraph::new(PathBuf::from("."), None)
    }

    #[test]
    fn evidence_refutes_and_invalidates_dependants() {
        let mut g = graph();
        let (claim, _) = g
            .add_node("Stop 在等待响应头时仍能生效", "claim", "hypothesis", None, "", &[], 0.0, Vec::new(), "")
            .unwrap();
        let (dependent, _) = g
            .add_node("因此 Stop 路径没有挂起风险", "conclusion", "hypothesis", None, "", &[claim.id.clone()], 0.0, Vec::new(), "")
            .unwrap();
        let (status, _, valid) = g
            .add_evidence(&claim.id, "source", "src/agent.rs:1", "源码显示 open 的 await 不在 select 中", false)
            .unwrap();
        assert_eq!(status, "refuted");
        assert!(valid);
        let dependent = g.nodes.iter().find(|n| n.id == dependent.id).unwrap();
        assert_eq!(dependent.status, "invalidated");
    }

    #[test]
    fn reasoning_does_not_upgrade_a_hypothesis() {
        let mut g = graph();
        let (node, _) = g
            .add_node("Seed 的取消链路可能丢消息", "claim", "hypothesis", None, "", &[], 0.0, Vec::new(), "")
            .unwrap();
        let (status, _, _) = g
            .add_evidence(&node.id, "reasoning", "", "我认为如此", true)
            .unwrap();
        assert_eq!(status, "unchanged");
        let node = g.nodes.iter().find(|n| n.id == node.id).unwrap();
        assert_eq!(node.status, "hypothesis");
    }

    #[test]
    fn injection_contains_focus_and_excludes_invalidated() {
        let mut g = graph();
        g.set_root("Seed 的整个模型运行链路是否顺畅？");
        let (focus, _) = g
            .add_node("取消时 ModelClient::open 没有超时", "claim", "hypothesis", Some("tool:t1".to_string()), "", &[], 0.0, Vec::new(), "")
            .unwrap();
        let (dead, _) = g
            .add_node("旧的错误结论", "claim", "hypothesis", None, "", &[], 0.0, Vec::new(), "")
            .unwrap();
        g.invalidate(&dead.id, "已被证据推翻").unwrap();
        let block = g.build_injection().unwrap();
        assert!(block.contains(&focus.id));
        assert!(block.contains("当前焦点"));
        assert!(block.contains("已失效、禁止作为依据的节点"));
    }

    #[test]
    fn duplicate_proposition_is_penalized_without_new_node() {
        let mut g = graph();
        let (first, dup, _) = g
            .propose("取消路径会丢消息", vec!["n>0".into()], "读 agent.rs", &[], None, "")
            .unwrap();
        assert!(!dup);
        let (second, dup, message) = g
            .propose("取消路径会丢消息", vec!["n>0".into()], "读 agent.rs", &[], None, "")
            .unwrap();
        assert!(dup);
        assert_eq!(first.id, second.id);
        assert!(message.contains("重复"));
        assert_eq!(g.nodes.len(), 1);
        assert_eq!(g.nodes[0].duplicate_count, 1);
        assert!(g.nodes[0].priority < first.priority);
    }

    #[test]
    fn verify_supported_requires_valid_source_and_unknown_requires_risk() {
        let mut g = graph();
        let (p, _, _) = g
            .propose("工具结果会持久化", vec![], "读 agent.rs", &[], None, "")
            .unwrap();
        let reasoning = g.verify(&p.id, "supported", "reasoning", "", "我觉得是", "");
        assert!(reasoning.is_err());
        let unknown = g.verify(&p.id, "unknown", "reasoning", "", "还没读", "risk: 需要读 agent.rs");
        assert!(unknown.is_ok());
        let node = g.nodes.iter().find(|n| n.id == p.id).unwrap();
        assert_eq!(node.status, "unknown");
        assert!(node.risk.contains("需要读"));
        let supported = g.verify(&p.id, "supported", "source", "src/agent.rs:1", "已读", "");
        assert!(supported.is_ok());
        let node = g.nodes.iter().find(|n| n.id == p.id).unwrap();
        assert_eq!(node.status, "supported");
        assert!(g.select_focus().is_none());
    }

    #[test]
    fn refuted_premise_invalidates_dependants_and_reduces_focus() {
        let mut g = graph();
        let (parent, _, _) = g
            .propose("前提 A", vec!["c1".into()], "读源码", &[], None, "")
            .unwrap();
        let (child, _, _) = g
            .propose("结论 B", vec![], "依赖 A", &[parent.id.clone()], None, "")
            .unwrap();
        let (third, _, _) = g
            .propose("仍然开放的命题", vec![], "读源码", &[], None, "")
            .unwrap();
        g.verify(&parent.id, "refuted", "source", "src/agent.rs:1", "反例", "")
            .unwrap();
        let parent = g.nodes.iter().find(|n| n.id == parent.id).unwrap();
        let child = g.nodes.iter().find(|n| n.id == child.id).unwrap();
        assert_eq!(parent.status, "refuted");
        assert_eq!(child.status, "invalidated");
        let focus = g.select_focus().expect("另一个命题仍可被调度");
        assert_eq!(focus.id, third.id);
    }

    #[test]
    fn pause_and_resume_control_scheduling() {
        let mut g = graph();
        let (p1, _, _) = g
            .propose("命题一", vec![], "读源码", &[], None, "")
            .unwrap();
        let (p2, _, _) = g
            .propose("命题二", vec![], "读源码", &[], None, "")
            .unwrap();
        g.nodes.iter_mut().find(|n| n.id == p1.id).unwrap().priority = 50.0;
        g.pause(&p1.id, "预算").unwrap();
        let focus = g.select_focus().unwrap();
        assert_eq!(focus.id, p2.id);
        g.resume(&p1.id).unwrap();
        assert_eq!(g.nodes.iter().find(|n| n.id == p1.id).unwrap().status, "hypothesis");
    }

    #[test]
    fn graph_operation_budget_is_enforced() {
        let mut g = graph();
        g.max_ops = 1;
        assert!(g.propose("命题一", vec![], "读源码", &[], None, "").is_ok());
        assert!(g.propose("命题二", vec![], "读源码", &[], None, "").is_err());
    }

    #[test]
    fn duplicate_observation_does_not_penalize_file_node() {
        let mut g = graph();
        let (first, _) = g
            .add_node("src/agent.rs", "file", "supported", Some("src/agent.rs".to_string()), "", &[], 10.0, Vec::new(), "")
            .unwrap();
        let (second, duplicate) = g
            .add_node("src/agent.rs", "file", "supported", Some("src/agent.rs".to_string()), "", &[], 10.0, Vec::new(), "")
            .unwrap();
        assert!(duplicate);
        assert_eq!(first.id, second.id);
        let node = g.nodes.iter().find(|n| n.id == first.id).unwrap();
        assert_eq!(node.priority, 10.0);
        assert_eq!(node.duplicate_count, 0);
    }
}
