"""Gold extraction from RAW file text (independent of the ingestion adapter in rd_common.unitize).
Facts: (doc, heading, key, header) -> cell, from markdown tables; plus six regex prose facts of SCOREBOARD.md."""
import sys, os; sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import re, os
import rd_common as c

NUM = re.compile(r"^[~<>]?-?\d[\d,]*(\.\d+)?\s?(%|x|ms|s|MB|GB|KB|us|ns|M|k)?$")
PROSE = [  # id, doc, question, line regex, value regex
    ("p_commit", "SCOREBOARD.md", "In SCOREBOARD, on which commit was the TPC-H scoreboard run measured?", r"^Run \d{4}", r"commit `(\w+)`"),
    ("p_date", "SCOREBOARD.md", "In SCOREBOARD, on what date was the TPC-H scoreboard run made?", r"^Run \d{4}", r"^Run (\d{4}-\d\d-\d\d)"),
    ("p_load", "SCOREBOARD.md", "In SCOREBOARD, how many seconds did KORE take to load the TPC-H data?", r"^TPC-H-shaped", r"Load: KORE ([\d.]+) s"),
    ("p_ratio", "SCOREBOARD.md", "In SCOREBOARD, what is the geometric mean ratio of KORE to DuckDB over the 22 TPC-H queries?", r"^Answers equal", r"ratio ([\d.]+)\. KORE faster"),
    ("p_faster", "SCOREBOARD.md", "In SCOREBOARD, on how many of the 22 TPC-H queries is KORE faster than DuckDB?", r"^Answers equal", r"KORE faster on (\d+) of 22"),
    ("p_synth", "SCOREBOARD.md", "In SCOREBOARD, what is the synthetic geometric mean of p50 for KORE?", r"^Synthetic geometric", r"p50: KORE ([\d.]+) ms"),
]


def table_facts(commit):
    facts = {}
    for path in c.md_files(commit):
        doc = os.path.basename(path)
        heading, hdr, prev = "", None, ""
        rows = {}
        for ln in c.blob(commit, path).split("\n"):
            m = re.match(r"^#{1,6}\s+(.*)$", ln)
            if m:
                heading, hdr = m.group(1).strip(), None
                continue
            if ln.lstrip().startswith("|"):
                cells = [x.strip() for x in ln.strip().strip("|").split("|")]
                if all(re.fullmatch(r":?-{2,}:?", x) for x in cells if x != "") and cells:
                    hdr = [x.strip() for x in prev.strip().strip("|").split("|")]
                elif hdr is not None and len(cells) == len(hdr) and ln.strip() != prev:
                    for j in range(1, len(hdr)):
                        k = (doc, heading, cells[0], hdr[j])
                        rows.setdefault(k, []).append(cells[j])
            else:
                hdr = None
            prev = ln
        for k, v in rows.items():
            if len(v) == 1:                      # unique fact only
                facts[k] = v[0]
    return facts


def prose_facts(commit):
    out = {}
    try:
        txt = c.blob(commit, "docs/SCOREBOARD.md")
    except Exception:
        return out
    for pid, doc, q, lre, vre in PROSE:
        for ln in txt.split("\n"):
            if re.search(lre, ln):
                m = re.search(vre, ln)
                if m:
                    out[pid] = m.group(1)
                    break
    return out
