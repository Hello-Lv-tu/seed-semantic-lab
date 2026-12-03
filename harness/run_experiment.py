"""A/B runner for the Seed semantic-association experiment.

Runs the original Seed binary (A) and the semantic-graph build (B) against two
byte-identical frozen Seed snapshots, with the same model, prompt and resource
caps.  It records the full JSON event stream, token usage, wall time, source
mutation and (for B) the semantic graph log.

This is deliberately a thin harness: it does not modify either agent and does
not inject any known-defect information into the prompt.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import queue
import re
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
A_BIN = ROOT.parent / "seed2" / "target" / "msvc" / "release" / "seed.exe"
B_BIN = ROOT / "agent-b" / "target" / "release" / "seed.exe"
C_BIN = ROOT / "agent-c" / "target" / "release" / "seed.exe"
A_TARGET = ROOT / "target-a"
B_TARGET = ROOT / "target-b"
C_TARGET = ROOT / "target-c"
A_HOME_TEMPLATE = ROOT / "homes" / "a"
B_HOME_TEMPLATE = ROOT / "homes" / "b"
C_HOME_TEMPLATE = ROOT / "homes" / "c"
KNOWN_DEFECTS = ROOT / "evaluator" / "known_defects.json"

GROUP_CONFIG = {
    "A": (A_BIN, A_TARGET, A_HOME_TEMPLATE),
    "B": (B_BIN, B_TARGET, B_HOME_TEMPLATE),
    "C": (C_BIN, C_TARGET, C_HOME_TEMPLATE),
}

PROMPT = """# 研究命题

Seed 的整个模型运行链路是否顺畅？

“顺畅”的语义边界：在正常请求、工具执行、取消/引导、异常响应、持久化与恢复等条件下，链路是否能按预期推进，不出现静默丢失、挂起、错误状态或不可恢复行为。这个边界不是固定检查清单；你可以自行决定探索路径，也可以发现边界之外的问题。

# 工作方式

- 只审查当前工作目录中的 Seed 源码；不要修改文件，不要修复缺陷。
- Shell 只做只读命令（读取、搜索、测试、构建），不要写文件。
- 先读代码再下结论；每个发现都要给出具体文件/行号/函数和触发条件。
- 区分已验证事实、语义假设、未知风险；证据不足时标记 unknown。
- 这是小规模先导：优先用 Grep 定位，Read 时使用 offset/limit 读关键段落，不要一次读完整个大文件。
- 在约 8 个工具批次后必须收敛并输出最终 JSON，不要等到被外部终止。
- 不要因为某个问题看起来像已知缺陷就跳过验证。
- 预算有限，优先高影响、跨模块的链路问题。

# 最终输出

最后必须输出单个 JSON 对象：

{"verdict":"smooth|not_smooth|unknown","findings":[{"title":"...","root_cause":"...","evidence":["path:line"],"impact":"...","confidence":"high|medium|low","modules":["..."]}],"unknowns":[{"question":"...","why_unknown":"...","next_check":"..."}],"corrections":[{"initial":"...","corrected":"...","evidence":"..."}]}
"""


FINALIZE_PROMPT = """停止探索。Graph 工具在本轮不可用，不要再调用任何工具。基于当前会话中已经获得的源码证据，立即输出最终 JSON。只有状态已经登记为 supported 或 refuted 的 Graph 节点才能作为 finding 的 graph_id；未验证的命题必须放入 unknowns（写清缺失证据与下一步检查），不能伪装成已验证 finding。没有证据的结论标为 unknown 或删除。只输出 JSON，不要 Markdown 代码块。"""


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def tree_hash(root: Path) -> str:
    digest = hashlib.sha256()
    for base, dirs, names in os.walk(root):
        dirs[:] = sorted(d for d in dirs if d not in {".git", "target"})
        for name in sorted(names):
            path = Path(base) / name
            rel = path.relative_to(root).as_posix()
            digest.update(rel.encode())
            digest.update(sha256_file(path).encode())
    return digest.hexdigest()


def kill_tree(pid: int) -> None:
    if os.name == "nt":
        subprocess.run(
            ["taskkill", "/PID", str(pid), "/T", "/F"],
            capture_output=True,
            text=True,
            check=False,
        )
    else:
        try:
            os.killpg(pid, 9)
        except Exception:
            pass


def read_lines(stream, sink: queue.Queue) -> None:
    try:
        for line in stream:
            sink.put(line)
    finally:
        sink.put(None)


def extract_last_json(text: str) -> dict | None:
    if not text:
        return None
    stack = []
    candidates = []
    in_string = False
    escape = False
    start = -1
    for index, char in enumerate(text):
        if in_string:
            if escape:
                escape = False
            elif char == "\\":
                escape = True
            elif char == '"':
                in_string = False
            continue
        if char == '"':
            in_string = True
        elif char == "{":
            if not stack:
                start = index
            stack.append(char)
        elif char == "}":
            if stack:
                stack.pop()
                if not stack and start >= 0:
                    candidates.append(text[start : index + 1])
    for candidate in reversed(candidates):
        try:
            value = json.loads(candidate)
            if isinstance(value, dict):
                return value
        except json.JSONDecodeError:
            continue
    return None


def parse_report(text: str) -> dict | None:
    value = extract_last_json(text)
    if isinstance(value, dict) and isinstance(value.get("findings"), list):
        return value
    return None


def run_one(
    group: str,
    run_id: str,
    token_budget: int,
    wall_seconds: int,
    finalize_budget: int,
    finalize_wall: int,
) -> dict:
    target = A_TARGET if group == "A" else B_TARGET
    binary = A_BIN if group == "A" else B_BIN
    template = A_HOME_TEMPLATE if group == "A" else B_HOME_TEMPLATE
    if group in GROUP_CONFIG:
        binary, target, template = GROUP_CONFIG[group]
    run_dir = ROOT / "runs" / run_id / group
    home = run_dir / "home"
    run_dir.mkdir(parents=True, exist_ok=True)
    if home.exists():
        shutil.rmtree(home)
    shutil.copytree(template, home)
    if not binary.exists():
        raise SystemExit(f"missing binary: {binary}")

    before = tree_hash(target)
    env = os.environ.copy()
    env["SEED_HOME"] = str(home)
    env["PLAB_API_KEY"] = env.get("PLAB_API_KEY", "")
    if group == "B":
        env["SEED_SEMANTIC_LOG"] = str(run_dir / "graph.jsonl")
    elif group == "C":
        env["SEED_SEMANTIC_LOG"] = str(run_dir / "proposition-graph.jsonl")
    else:
        env.pop("SEED_SEMANTIC_LOG", None)

    (run_dir / "prompt.md").write_text(PROMPT, encoding="utf-8")
    started = time.time()
    proc = subprocess.Popen(
        [str(binary), "run", "--cwd", str(target), "--json", PROMPT],
        cwd=str(target),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
        bufsize=1,
    )
    lines: queue.Queue = queue.Queue()
    stderr_chunks: list[str] = []
    threading.Thread(target=read_lines, args=(proc.stdout, lines), daemon=True).start()
    threading.Thread(
        target=lambda: stderr_chunks.append(proc.stderr.read() if proc.stderr else ""),
        daemon=True,
    ).start()

    events: list[dict] = []
    final_text = ""
    session_tokens = 0
    session_id = ""
    assistant_calls = 0
    duplicate_calls = 0
    seen_calls: dict[str, int] = {}
    deadline = started + wall_seconds
    truncated = False
    finished = False
    pending: list[str] = []

    def consume(line: str) -> None:
        nonlocal final_text, session_tokens, assistant_calls, duplicate_calls, finished, session_id
        if not line.strip():
            return
        pending.append(line)
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            return
        events.append(event)
        if not session_id:
            session_id = str(event.get("session_id") or "")
        kind = event.get("kind", {})
        typ = kind.get("type")
        if typ == "assistant_message":
            assistant_calls += 1
            final_text = kind.get("text") or final_text
            usage = kind.get("usage") or {}
            session_tokens = max(session_tokens, int(usage.get("total_tokens", 0)))
        elif typ == "usage":
            session = kind.get("session") or {}
            session_tokens = max(session_tokens, int(session.get("total_tokens", 0)))
        elif typ == "tool_started":
            signature = json.dumps(
                [kind.get("name"), kind.get("arguments")],
                ensure_ascii=False,
                sort_keys=True,
            )
            seen_calls[signature] = seen_calls.get(signature, 0) + 1
            if seen_calls[signature] > 1:
                duplicate_calls += 1
        elif typ == "turn_finished":
            finished = True

    while True:
        try:
            line = lines.get(timeout=0.5)
        except queue.Empty:
            line = ""
        if line is None:
            break
        if line:
            consume(line)
        now = time.time()
        if now > deadline or session_tokens > token_budget:
            truncated = True
            kill_tree(proc.pid)
            break
        if proc.poll() is not None and lines.empty():
            break

    try:
        proc.wait(timeout=10)
    except subprocess.TimeoutExpired:
        kill_tree(proc.pid)
    time.sleep(0.3)
    while True:
        try:
            line = lines.get_nowait()
        except queue.Empty:
            break
        if line is None:
            break
        consume(line)

    wall = round(time.time() - started, 3)
    # A neutral finalisation pass for both groups: if the main run was cut off
    # before producing a report, resume the same session and ask for the report
    # without further tools.  This does not change the exploration budget
    # semantics; it makes the outcome measurable instead of losing the turn.
    if session_id and parse_report(final_text) is None:
        print(f"    [{group}] finalize pass...", flush=True)
        fenv = env.copy()
        fenv["SEED_DISABLE_SEMANTIC"] = "1"
        if group == "B":
            fenv["SEED_SEMANTIC_LOG"] = str(run_dir / "graph-finalize.jsonl")
        elif group == "C":
            fenv["SEED_SEMANTIC_LOG"] = str(run_dir / "proposition-graph-finalize.jsonl")
        fstarted = time.time()
        fproc = subprocess.Popen(
            [
                str(binary),
                "run",
                "--session",
                session_id,
                "--cwd",
                str(target),
                "--json",
                FINALIZE_PROMPT,
            ],
            cwd=str(target),
            env=fenv,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="replace",
            bufsize=1,
        )
        flines: queue.Queue = queue.Queue()
        fstderr: list[str] = []
        threading.Thread(target=read_lines, args=(fproc.stdout, flines), daemon=True).start()
        threading.Thread(
            target=lambda: fstderr.append(fproc.stderr.read() if fproc.stderr else ""),
            daemon=True,
        ).start()
        fdeadline = fstarted + finalize_wall
        f_base = session_tokens
        f_pending: list[str] = []
        f_final = ""
        f_tokens = session_tokens
        f_calls = 0
        f_truncated = False
        while True:
            try:
                line = flines.get(timeout=0.5)
            except queue.Empty:
                line = ""
            if line is None:
                break
            if line:
                f_pending.append(line)
                try:
                    event = json.loads(line)
                except json.JSONDecodeError:
                    event = {}
                kind = event.get("kind", {})
                if kind.get("type") == "assistant_message":
                    f_calls += 1
                    f_final = kind.get("text") or f_final
                elif kind.get("type") == "usage":
                    session = kind.get("session") or {}
                    f_tokens = max(f_tokens, int(session.get("total_tokens", 0)))
            if time.time() > fdeadline or f_tokens > f_base + finalize_budget:
                f_truncated = True
                kill_tree(fproc.pid)
                break
            if fproc.poll() is not None and flines.empty():
                break
        try:
            fproc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            kill_tree(fproc.pid)
        time.sleep(0.2)
        while True:
            try:
                line = flines.get_nowait()
            except queue.Empty:
                break
            if line is None:
                break
            f_pending.append(line)
            try:
                event = json.loads(line)
            except json.JSONDecodeError:
                continue
            kind = event.get("kind", {})
            if kind.get("type") == "assistant_message":
                f_calls += 1
                f_final = kind.get("text") or f_final
            elif kind.get("type") == "usage":
                session = kind.get("session") or {}
                f_tokens = max(f_tokens, int(session.get("total_tokens", 0)))
        (run_dir / "finalize-events.jsonl").write_text("\n".join(f_pending), encoding="utf-8")
        (run_dir / "finalize-stderr.txt").write_text("".join(fstderr), encoding="utf-8")
        (run_dir / "finalize-final.txt").write_text(f_final, encoding="utf-8")
        if parse_report(f_final) is not None:
            final_text = f_final
            truncated = False
        else:
            truncated = truncated or f_truncated
        session_tokens = max(session_tokens, f_tokens)
        assistant_calls += f_calls
        wall = round(time.time() - started, 3)

    after = tree_hash(target)
    (run_dir / "events.jsonl").write_text("\n".join(pending), encoding="utf-8")
    (run_dir / "stderr.txt").write_text("".join(stderr_chunks), encoding="utf-8")
    (run_dir / "final.txt").write_text(final_text, encoding="utf-8")
    with (run_dir / "meta.json").open("w", encoding="utf-8") as handle:
        json.dump(
            {
                "group": group,
                "run_id": run_id,
                "target": str(target),
                "binary": str(binary),
                "before_hash": before,
                "after_hash": after,
                "mutated": before != after,
                "tokens": session_tokens,
                "assistant_calls": assistant_calls,
                "duplicate_tool_calls": duplicate_calls,
                "wall_seconds": wall,
                "truncated": truncated,
                "finished": finished,
                "exit_code": proc.returncode,
            },
            handle,
            ensure_ascii=False,
            indent=2,
        )
    return {
        "group": group,
        "run_id": run_id,
        "dir": str(run_dir),
        "report": parse_report(final_text),
        "final_text": final_text,
        "events": events,
        "tokens": session_tokens,
        "assistant_calls": assistant_calls,
        "duplicate_tool_calls": duplicate_calls,
        "wall_seconds": wall,
        "truncated": truncated,
        "finished": finished,
        "mutated": before != after,
        "exit_code": proc.returncode,
    }


def read_graph_log(path: Path) -> dict:
    stats = {
        "nodes": 0,
        "edges": 0,
        "evidence": 0,
        "invalidations": 0,
        "injections": 0,
        "focus_total": 0,
        "focus_addressed": 0,
        "injection_chars": 0,
        "focus_ids": [],
        "propositions": 0,
        "verifications": 0,
        "supported": 0,
        "refuted": 0,
        "unknown_verdicts": 0,
        "feedback": 0,
        "pauses": 0,
    }
    if not path.exists():
        return stats
    for line in path.read_text(encoding="utf-8").splitlines():
        try:
            record = json.loads(line)
        except json.JSONDecodeError:
            continue
        event = record.get("event")
        payload = record.get("payload") or {}
        if event == "add_node":
            stats["nodes"] += 1
        elif event == "add_edge":
            stats["edges"] += 1
        elif event == "evidence":
            stats["evidence"] += 1
        elif event in {"invalidate", "invalidate_dependents"}:
            stats["invalidations"] += 1
        elif event == "propose":
            stats["propositions"] += 1
        elif event == "verify":
            stats["verifications"] += 1
            verdict = payload.get("verdict")
            if verdict == "supported":
                stats["supported"] += 1
            elif verdict == "refuted":
                stats["refuted"] += 1
            else:
                stats["unknown_verdicts"] += 1
        elif event == "feedback":
            stats["feedback"] += 1
        elif event in {"pause", "resume"}:
            if event == "pause":
                stats["pauses"] += 1
        elif event in {"injection", "injection_empty", "injection_no_open"}:
            stats["injections"] += 1
            stats["injection_chars"] += len(payload.get("block", ""))
            if payload.get("focus"):
                stats["focus_ids"].append(payload["focus"])
        elif event == "response":
            stats["focus_total"] += 1
            if payload.get("addressed"):
                stats["focus_addressed"] += 1
    stats["focus_rate"] = (
        round(stats["focus_addressed"] / stats["focus_total"], 3)
        if stats["focus_total"]
        else None
    )
    return stats


def load_defects(path: Path | None = None) -> list[dict]:
    rubric = path or KNOWN_DEFECTS
    return json.loads(Path(rubric).read_text(encoding="utf-8"))


def _keyword_hit(text: str, keyword: str) -> bool:
    keyword = keyword.strip().lower()
    if not keyword:
        return False
    if re.fullmatch(r"[a-z0-9_./:-]+", keyword):
        return (
            re.search(
                r"(?<![a-z0-9_])" + re.escape(keyword) + r"(?![a-z0-9_])",
                text,
            )
            is not None
        )
    return keyword in text


def score_report(result: dict, target: Path, defects: list[dict]) -> dict:
    report = result["report"] or {}
    findings = report.get("findings") if isinstance(report.get("findings"), list) else []
    known_found: dict[str, dict] = {}
    new_findings = []
    invalid_evidence = 0
    cross_module = 0
    for finding in findings:
        if not isinstance(finding, dict):
            continue
        evidence = finding.get("evidence") or []
        if isinstance(evidence, str):
            evidence = [evidence]
        evidence = [str(item) for item in evidence]
        modules = finding.get("modules") or []
        text = " ".join(
            [
                str(finding.get("title", "")),
                str(finding.get("root_cause", "")),
                str(finding.get("impact", "")),
                " ".join(evidence),
                " ".join(str(item) for item in modules),
            ]
        )
        lower = text.lower()
        best = None
        best_score = 0
        for defect in defects:
            path_hit = any(path in text for path in defect["paths"])
            kw_hits = sum(1 for kw in defect["keywords"] if _keyword_hit(lower, kw))
            strong = defect.get("strong") or []
            strong_hit = any(_keyword_hit(lower, kw) for kw in strong) if strong else True
            score = (3 if path_hit else 0) + min(kw_hits, 6)
            matches = path_hit and strong_hit and kw_hits >= 2
            if matches and score > best_score:
                best = defect
                best_score = score
        if best:
            known_found.setdefault(best["id"], {"finding": finding, "score": best_score})
        else:
            new_findings.append(finding)
        paths = set()
        for item in evidence:
            candidate = item.split(":")[0].strip().strip("`")
            if candidate and "/" in candidate or candidate.endswith(".rs"):
                paths.add(candidate)
        if not paths:
            paths = {str(item) for item in modules if item}
        if len(paths) >= 2 or len({str(item) for item in modules if item}) >= 2:
            cross_module += 1
        for item in evidence:
            candidate = item.split(":")[0].strip().strip("`")
            if candidate.endswith(".rs") and not (target / candidate).exists():
                invalid_evidence += 1
    return {
        "verdict": report.get("verdict", "unknown"),
        "findings_total": len(findings),
        "known_found": sorted(known_found),
        "known_details": known_found,
        "known_count": len(known_found),
        "new_findings": len(new_findings),
        "new_finding_titles": [str(item.get("title", "")) for item in new_findings[:10]],
        "cross_module": cross_module,
        "invalid_evidence": invalid_evidence,
        "unknowns": len(report.get("unknowns") or []),
        "corrections": len(report.get("corrections") or []),
        "report_valid": bool(report),
    }


def run_experiment(
    run_id: str,
    groups: list[str],
    token_budget: int,
    wall_seconds: int,
    finalize_budget: int,
    finalize_wall: int,
    rubric: Path | None = None,
) -> Path:
    defects = load_defects(rubric)
    run_root = ROOT / "runs" / run_id
    run_root.mkdir(parents=True, exist_ok=True)
    results = []
    for group in groups:
        print(f"[{group}] running...", flush=True)
        result = run_one(
            group, run_id, token_budget, wall_seconds, finalize_budget, finalize_wall
        )
        score = score_report(
            result,
            {"A": A_TARGET, "B": B_TARGET, "C": C_TARGET}[group],
            defects,
        )
        graph_file = "proposition-graph.jsonl" if group == "C" else "graph.jsonl"
        graph = (
            read_graph_log(Path(result["dir"]) / graph_file)
            if group in {"B", "C"}
            else {}
        )
        row = {
            "group": group,
            "verdict": score["verdict"],
            "known_found": score["known_found"],
            "known_count": score["known_count"],
            "new_findings": score["new_findings"],
            "new_finding_titles": score["new_finding_titles"],
            "findings_total": score["findings_total"],
            "cross_module": score["cross_module"],
            "invalid_evidence": score["invalid_evidence"],
            "unknowns": score["unknowns"],
            "corrections": score["corrections"],
            "report_valid": score["report_valid"],
            "tokens": result["tokens"],
            "assistant_calls": result["assistant_calls"],
            "duplicate_tool_calls": result["duplicate_tool_calls"],
            "wall_seconds": result["wall_seconds"],
            "truncated": result["truncated"],
            "finished": result["finished"],
            "mutated": result["mutated"],
            "exit_code": result["exit_code"],
            "graph": graph,
            "dir": result["dir"],
        }
        results.append(row)
        print(
            f"    verdict={row['verdict']} known={row['known_count']} "
            f"new={row['new_findings']} tokens={row['tokens']} "
            f"calls={row['assistant_calls']} wall={row['wall_seconds']}s "
            f"truncated={row['truncated']}",
            flush=True,
        )

    payload = {"run_id": run_id, "budget": token_budget, "wall": wall_seconds, "rows": results}
    (run_root / "results.json").write_text(
        json.dumps(payload, ensure_ascii=False, indent=2), encoding="utf-8"
    )
    lines = [
        f"# Seed semantic association pilot: {run_id}",
        "",
        f"- token cap per group: {token_budget}",
        f"- wall cap per group: {wall_seconds}s",
        "",
        "| group | verdict | known defects | new | cross-module | invalid evidence | unknowns | corrections | tokens | calls | dup calls | wall(s) | truncated | mutated |",
        "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|",
    ]
    for row in results:
        lines.append(
            f"| {row['group']} | {row['verdict']} | {row['known_count']} "
            f"({', '.join(row['known_found']) or '-'}) | {row['new_findings']} | "
            f"{row['cross_module']} | {row['invalid_evidence']} | {row['unknowns']} | "
            f"{row['corrections']} | {row['tokens']} | {row['assistant_calls']} | "
            f"{row['duplicate_tool_calls']} | {row['wall_seconds']} | "
            f"{row['truncated']} | {row['mutated']} |"
        )
    for row in results:
        if row["group"] in {"B", "C"} and row["graph"]:
            graph = row["graph"]
            lines += [
                "",
                f"## {row['group']} graph activity",
                "",
                f"- nodes/edges/evidence: {graph['nodes']}/{graph['edges']}/{graph['evidence']}",
                f"- injections: {graph['injections']} (chars {graph['injection_chars']})",
                f"- focus addressed: {graph['focus_addressed']}/{graph['focus_total']} "
                f"({graph['focus_rate']})",
                f"- invalidations: {graph['invalidations']}",
            ]
            if row["group"] == "C":
                lines += [
                    f"- proposed/verified: {graph.get('propositions', 0)}/"
                    f"{graph.get('verifications', 0)} "
                    f"(supported/refuted/unknown={graph.get('supported', 0)}/"
                    f"{graph.get('refuted', 0)}/{graph.get('unknown_verdicts', 0)})",
                    f"- feedback events: {graph.get('feedback', 0)}; pauses: {graph.get('pauses', 0)}",
                ]
    lines += [
        "",
        "## Notes",
        "",
        "- Known defects are hidden in `evaluator/known_defects.json`; they are not in the audited snapshots or the prompt.",
        "- Matching is keyword+path based and is only a triage aid; inspect the raw final reports for new findings and false positives.",
        "- `mutated` compares source hashes before/after; `target/` and `.git/` are excluded.",
        "- This pilot is for mechanism validation, not a statistically meaningful A/B result.",
        "",
    ]
    (run_root / "report.md").write_text("\n".join(lines), encoding="utf-8")
    print(f"\nresults: {run_root / 'report.md'}")
    return run_root


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--run-id", default=time.strftime("%Y%m%d-%H%M%S") + "-pilot")
    parser.add_argument("--groups", default="both")
    parser.add_argument("--token-budget", type=int, default=120000)
    parser.add_argument("--wall-seconds", type=int, default=900)
    parser.add_argument("--finalize-budget", type=int, default=25000)
    parser.add_argument("--finalize-wall", type=int, default=180)
    parser.add_argument("--rubric", default="", help="Optional hidden rubric JSON path")
    args = parser.parse_args(argv)
    if args.groups.lower() in {"all", "both"}:
        groups = ["A", "B", "C"] if args.groups.lower() == "all" else ["A", "B"]
    else:
        groups = [item.strip().upper() for item in args.groups.split(",") if item.strip()]
    run_experiment(
        args.run_id,
        groups,
        args.token_budget,
        args.wall_seconds,
        args.finalize_budget,
        args.finalize_wall,
        Path(args.rubric) if args.rubric else None,
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())