"""Re-score an existing pilot without another model call.

Keeps the original results/report intact and writes *-rescored files, because
the hidden rubric may be tightened after manual review.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

from run_experiment import (  # noqa: E402
    A_TARGET,
    B_TARGET,
    C_TARGET,
    load_defects,
    parse_report,
    read_graph_log,
    score_report,
)


def main(run_dir: str) -> int:
    root = Path(run_dir)
    payload = json.loads((root / "results.json").read_text(encoding="utf-8"))
    defects = load_defects()
    rows = []
    for row in payload["rows"]:
        group_dir = root / row["group"]
        text = ""
        for name in ("finalize-final.txt", "final.txt"):
            path = group_dir / name
            if path.exists():
                candidate = path.read_text(encoding="utf-8")
                if candidate.strip():
                    text = candidate
                    if parse_report(candidate):
                        break
        report = parse_report(text)
        score = score_report(
            {"report": report},
            {"A": A_TARGET, "B": B_TARGET, "C": C_TARGET}[row["group"]],
            defects,
        )
        row = dict(row)
        for key in (
            "verdict",
            "known_found",
            "known_count",
            "new_findings",
            "new_finding_titles",
            "cross_module",
            "invalid_evidence",
            "unknowns",
            "corrections",
            "report_valid",
        ):
            row[key] = score[key]
        row["graph"] = (
            read_graph_log(
                group_dir
                / ("proposition-graph.jsonl" if row["group"] == "C" else "graph.jsonl")
            )
            if row["group"] in {"B", "C"}
            else {}
        )
        rows.append(row)

    lines = [
        f"# Rescored pilot: {payload['run_id']}",
        "",
        "| group | verdict | known | new | cross | invalid ev | unknowns | corrections | tokens | calls | wall | truncated |",
        "|---|---|---|---|---|---|---|---|---|---|---|---|",
    ]
    for row in rows:
        lines.append(
            f"| {row['group']} | {row['verdict']} | {row['known_count']} "
            f"({', '.join(row['known_found']) or '-'}) | {row['new_findings']} | "
            f"{row['cross_module']} | {row['invalid_evidence']} | {row['unknowns']} | "
            f"{row['corrections']} | {row['tokens']} | {row['assistant_calls']} | "
            f"{row['wall_seconds']} | {row['truncated']} |"
        )
    for row in rows:
        if row["group"] == "B":
            graph = row.get("graph") or {}
            lines += [
                "",
                "## B graph",
                "",
                f"- nodes/edges/evidence: {graph.get('nodes')}/{graph.get('edges')}/{graph.get('evidence')}",
                f"- injections: {graph.get('injections')}",
                f"- focus: {graph.get('focus_addressed')}/{graph.get('focus_total')}",
                f"- invalidations: {graph.get('invalidations')}",
            ]
    (root / "report-rescored.md").write_text("\n".join(lines), encoding="utf-8")
    (root / "results-rescored.json").write_text(
        json.dumps({"run_id": payload["run_id"], "rows": rows}, ensure_ascii=False, indent=2),
        encoding="utf-8",
    )
    print("\n".join(lines))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1]))
