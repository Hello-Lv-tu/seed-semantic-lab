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

pub const STATUSES: &[&str] = &["hypothesis", "supported", "refuted", "unknown", "invalidated"];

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
    ) -> Result<(GraphNode, bool), String> {
        let text = text.trim();
        if text.len() < 3 {
            return Err("node text 太短".to_string());
        }
        let key = Self::normalize(text);
        let existing = self
            .nodes
            .iter()
            .find(|n| Self::normalize(&n.text) == key)
            .cloned();
        if let Some(existing) = existing {
            self.log(
                "node_duplicate",
                json!({"id": existing.id, "text": existing.text}),
            );
            return Ok((existing, true));
        }
        let kind = if kind.trim().is_empty() { "concept" } else { kind.trim() };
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
        };
        self.next_node += 1;
        self.nodes.push(node.clone());
        self.log(
            "add_node",
            json!({"id": node.id, "text": node.text, "kind": node.kind, "status": node.status, "source": node.source}),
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
        if source.starts_with("tool:")
            || source.starts_with("test:")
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
            "hypothesis" => 40.0,
            "unknown" => 25.0,
            "supported" => 8.0,
            "refuted" => 4.0,
            _ => 0.0,
        };
        let kind = match node.kind.as_str() {
            "proposition" | "claim" | "risk" => 12.0,
            "behavior" | "concept" => 9.0,
            "file" | "symbol" | "observation" => 3.0,
            _ => 4.0,
        };
        let stale_penalty = (node.focus_count as f64) * 12.0;
        let unresolved_bonus = if node.focus_count > 0 && node.addressed_count == 0 { 4.0 } else { 0.0 };
        let meta_penalty = if node.source.is_none()
            && self.degree(&node.id) == 0
            && node.text.chars().count() > 24
            && matches!(node.kind.as_str(), "concept" | "claim" | "proposition")
        {
            25.0
        } else {
            0.0
        };
        base + kind + node.priority + self.degree(&node.id) as f64 * 3.0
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
            .filter(|n| !matches!(n.status.as_str(), "invalidated" | "refuted"))
            .max_by(|a, b| self.score_node(a).total_cmp(&self.score_node(b)))
            .map(|n| (n.id.clone(), self.score_node(n)));
        let edge = self
            .edges
            .iter()
            .filter(|e| !matches!(e.status.as_str(), "invalidated" | "refuted"))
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
        format!(
            "- {} [{} / {}] {}{}{}",
            node.id, node.kind, node.status, truncate(&node.text, 160), source, evidence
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
        let focus = self.select_focus()?;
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
            "file" => "本轮先从该文件找出一个具体机制/行为，用 Graph 记录 claim（kind=claim/behavior，source=path:line），并连接到该文件节点；不要只总结文件。",
            "observation" => "本轮把这条观察转成具体机制：哪个函数/状态/条件导致了这个现象？用 Graph 记录 claim 并附源码行号。",
            "edge" => "本轮检查这条关系是否真的有源码证据：两端节点是否真的存在这种关系；确认或推翻后记录 evidence。",
            _ => "本轮先处理当前焦点。用 Read/Grep/Shell/测试获取客观证据；如果确认或推翻某个节点/关系，用 Graph 的 evidence/refute 记录来源；如果确认焦点无关，也要记录原因再转向。",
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
        if tool == "Graph" || self.nodes.len() > 120 {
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
            "nodes={} edges={} root={}",
            self.nodes.len(),
            self.edges.len(),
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
            .add_node("Stop 在等待响应头时仍能生效", "claim", "hypothesis", None, "", &[], 0.0)
            .unwrap();
        let (dependent, _) = g
            .add_node("因此 Stop 路径没有挂起风险", "conclusion", "hypothesis", None, "", &[claim.id.clone()], 0.0)
            .unwrap();
        let (status, _, valid) = g
            .add_evidence(&claim.id, "source", "tool:call_1", "源码显示 open 的 await 不在 select 中", false)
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
            .add_node("Seed 的取消链路可能丢消息", "claim", "hypothesis", None, "", &[], 0.0)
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
            .add_node("取消时 ModelClient::open 没有超时", "claim", "hypothesis", Some("tool:t1".to_string()), "", &[], 0.0)
            .unwrap();
        let (dead, _) = g
            .add_node("旧的错误结论", "claim", "hypothesis", None, "", &[], 0.0)
            .unwrap();
        g.invalidate(&dead.id, "已被证据推翻").unwrap();
        let block = g.build_injection().unwrap();
        assert!(block.contains(&focus.id));
        assert!(block.contains("当前焦点"));
        assert!(block.contains("已失效、禁止作为依据的节点"));
    }
}
