#!/usr/bin/env python3
"""Capture simple-query answers from the official desktop HTTP API on query-graph."""

import argparse
import datetime
import hashlib
import json
import os
from pathlib import Path
import sys
import time

from capture_official_api import DEFAULT_URL, REPO_ROOT, call, redact, write_fixtures


GRAPH = REPO_ROOT / "fixtures/corpus/query-graph"
METHOD = "logseq.DB.q"
CASES = {
    "custom-title": "(between [[28 Feb 2024 Wednesday]] [[01 Mar 2024 Friday]])",
    "leap-day": "(between [[29 Feb 2024 Thursday]] [[29 Feb 2024 Thursday]])",
    "reversed-range": "(between [[01 Mar 2024 Friday]] [[28 Feb 2024 Wednesday]])",
    "default-title": "(between [[Feb 29th, 2024]] [[Feb 29th, 2024]])",
    "iso-title": "(between [[2024-02-29]] [[2024-02-29]])",
    "filename-title": "(between [[2024_02_29]] [[2024_02_29]])",
    "unpadded-title": "(between [[2024-2-29]] [[2024-2-29]])",
    "unpadded-custom-title": "(between [[1 Mar 2024 Friday]] [[1 Mar 2024 Friday]])",
    "title-full-month": "(between [[29 February 2024 Thursday]] [[29 February 2024 Thursday]])",
    "title-two-digit-year": "(between [[29 Feb 24 Thursday]] [[29 Feb 24 Thursday]])",
    "non-english-title": "(between [[29 févr. 2024 Thursday]] [[29 févr. 2024 Thursday]])",
    "wrong-weekday": "(between [[29 Feb 2024 Monday]] [[29 Feb 2024 Monday]])",
    "missing-endpoint-page": "(between [[27 Feb 2024 Tuesday]] [[29 Feb 2024 Thursday]])",
    "bad-title": "(between [[not a date]] today)",
    "invalid-leap-day": "(between [[29 Feb 2023 Wednesday]] [[29 Feb 2023 Wednesday]])",
    "relative-days": "(between -1d +1d)",
    "relative-keywords": "(between yesterday tomorrow)",
    "relative-weeks": "(between -1w today)",
    "relative-months": "(between -1m today)",
    "relative-years": "(between -1y today)",
    "relative-unknown-unit": "(between today +3q)",
    "relative-unknown-word": "(between gemini yesterday)",
    "now": "(between now today)",
    "now-and-yesterday": "(between now yesterday)",
    "relative-unsigned": "(between 1d today)",
    "integer-day": "(between 20240229 20240229)",
    "timestamp-between": "(between created-at -1d today)",
    "scheduled": "(scheduled [[29 Feb 2024 Thursday]])",
    "deadline": "(deadline [[01 Mar 2024 Friday]])",
    "task": "(task todo DOING)",
    "todo-alias": "(todo ToDo)",
    "task-list": "(task [todo doing])",
    "priority": "(priority a C)",
    "priority-list": "(priority [a C])",
    "combined": "(and (task TODO DOING) (priority A))",
    "invalid-task": "(task someday)",
    "invalid-priority": "(priority d)",
    "no-task-operand": "(task)",
    "no-matches": "(task CANCELED)",
    "nested-boolean": "(and (or (task TODO) (task DONE)) (not (priority C)))",
    "nested-page-ref": "(and [[Query Cases]] (or (task TODO) (task DONE)))",
    "multi-not": "(and (task TODO DOING) (not (task TODO) (priority A)))",
    "property": "(property rank)",
    "page-property": "(page-property tags [[query-probe]])",
    "sort-asc": "(and (property rank) (sort-by rank asc))",
    "sort-desc": "(and (property rank) (sort-by rank desc))",
    "sort-default": "(and (property rank) (sort-by rank))",
    "sort-key": "(and (property rank) (sort-by Mixed_Rank asc))",
    "sort-canonical-key": "(and (property mixed-rank) (sort-by mixed-rank asc))",
    "sort-ties-and-missing": "(and (task TODO DOING DONE) (sort-by rank asc))",
    "sort-missing-desc": "(and (task TODO DOING DONE) (sort-by rank desc))",
    "sort-only": "(sort-by rank)",
    "sort-in-or": "(or (property rank) (sort-by rank asc))",
    "sort-in-not": "(and (property rank) (not (sort-by rank asc)))",
    "sort-in-and": "(and (task TODO) (and (property rank) (sort-by rank asc)))",
    "sort-twice": "(and (property rank) (sort-by rank asc) (sort-by rank desc))",
    "sort-invalid-order": "(and (property rank) (sort-by rank sideways))",
    "sample": "(and (task DONE) (sample 1))",
    "all-page-tags": "(all-page-tags)",
    "content-case": '"q1 leap day"',
    "advanced": "[:find ?b :where [?b :block/content]]",
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("graph_root", type=Path, help="a disposable copy of the public query-graph")
    options = parser.parse_args()
    token = os.environ.get("LOGSEQ_API_TOKEN")
    if not token:
        parser.error("LOGSEQ_API_TOKEN is required")
    if time.tzname[0] != "UTC":
        parser.error("run both Logseq and this capture in UTC")
    root = options.graph_root.resolve()
    if root == GRAPH.resolve() or root.name != GRAPH.name:
        parser.error("open a disposable copy named query-graph in Logseq")
    try:
        capture(root, token)
    except (OSError, ValueError) as error:
        print(f"capture failed: {redact(error, token)}", file=sys.stderr)
        return 1
    return 0


def capture(root, token):
    url = os.environ.get("LOGSEQ_API_URL", DEFAULT_URL)

    def read(method, *args):
        return call(url, method, list(args), token, timeout=15)

    # Validate both the active graph and source files before querying. Ignore only desktop
    # metadata outside the source paths; do not collect an unrelated graph's answers.
    current = read("logseq.Editor.getCurrentGraph")
    if not isinstance(current, dict) or current.get("path") != str(root):
        raise ValueError("the official API is not on the supplied graph")
    path_names = sorted(p.relative_to(GRAPH).as_posix() for p in GRAPH.rglob("*") if p.is_file())
    actual = sorted(p.relative_to(root).as_posix() for directory in ("pages", "journals")
                    for p in (root / directory).rglob("*.md"))
    if actual != [name for name in path_names if name.endswith(".md")]:
        raise ValueError("the active graph's Markdown file list differs from the public fixture")
    files = {}
    for name in path_names:
        source = (GRAPH / name).read_bytes()
        if (root / name).read_bytes() != source:
            raise ValueError(f"the active graph differs from the public fixture: {name}")
        files[name] = hashlib.sha256(source).hexdigest()
    config = read("logseq.App.getUserConfigs")
    if config.get("preferredDateFormat") != "dd MMM yyyy EEEE":
        raise ValueError("the official graph is not using the custom journal title format")

    stamp = datetime.datetime.now(datetime.timezone.utc).replace(microsecond=0)
    if "Q1 today" not in (root / stamp.strftime("journals/%Y_%m_%d.md")).read_text():
        raise ValueError("the relative-date journals must be aligned with the capture day")
    cases = {}
    for name, query in CASES.items():
        cases[name] = {"args": [query], "result": read(METHOD, query)}

    page_args = ["Query Cases"]
    page_method = "logseq.Editor.getPageBlocksTree"
    page = read(page_method, *page_args)
    leap_day = cases["leap-day"]["result"]
    if (not page or not isinstance(leap_day, list) or len(leap_day) != 1
            or leap_day[0]["page"]["originalName"] != "29 Feb 2024 Thursday"
            or not cases["task"]["result"]):
        raise ValueError("the synthetic graph did not finish indexing")
    if read("logseq.Editor.getCurrentGraph") != current:
        raise ValueError("the active graph changed during capture")
    if datetime.datetime.now(datetime.timezone.utc).date() != stamp.date():
        raise ValueError("the UTC day changed during capture; rerun the batch")
    record = {
        "schema": "logseq-graph/official-query-baseline/1",
        "method": METHOD,
        "logseq_version": "0.10.9",
        "captured_at": stamp.isoformat(),
        "today": stamp.date().isoformat(),
        "timezone": "UTC",
        "graph": {"source": GRAPH.relative_to(REPO_ROOT).as_posix(), "files_sha256": files,
                  "journal_title_format": config["preferredDateFormat"]},
        "cases": cases,
        "page_tree": {"method": page_method, "args": page_args, "result": page},
    }
    if token in json.dumps(record):
        raise ValueError("refusing to write a fixture containing the bearer token")
    write_fixtures(GRAPH.parent, [("query-graph-logseq-0.10.9.json", record)])
    print(f"Captured {len(cases)} official {METHOD} answers and the page tree.")


if __name__ == "__main__":
    sys.exit(main())
