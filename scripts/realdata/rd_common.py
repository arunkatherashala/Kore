"""Shared helpers for the real-data proof (docs/REALDATA_PROOF.md). Python stdlib only, run with -I."""
import csv, json, math, os, random, re, subprocess, sys, tempfile, datetime

REPO = os.environ.get("RD_REPO", os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
REF = "origin/master-kore-engine"
T_DEV, T0, T1 = "27a19c0f", "bdb4dd35", "f12c4de2"   # docs commits (see prereg doc)
OWNER = "rdproof"
STOP = set("a an the and or of to in on at for with by from is are was were be been it its this that these those what which who how many much does do did under".split())


def git(*a, check=True):
    r = subprocess.run(["git", "-C", REPO] + list(a), capture_output=True, text=True, encoding="utf-8", errors="replace")
    if check and r.returncode != 0:
        raise RuntimeError("git %s: %s" % (a, r.stderr[:300]))
    return r.stdout


def md_files(commit):
    return [p for p in git("ls-tree", "-r", "--name-only", commit, "--", "docs").split("\n") if p.endswith(".md")]


def blob(commit, path):
    return git("show", "%s:%s" % (commit, path))


def iso(epoch):
    return datetime.datetime.fromtimestamp(int(epoch), datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def blame_dates(commit, path):
    """ISO author time of the commit that last changed each line (real time from git history)."""
    out = git("blame", "--line-porcelain", commit, "--", path)
    return [iso(m.group(1)) for m in re.finditer(r"^author-time (\d+)$", out, re.M)]


def toks(s):
    return [t for t in re.findall(r"[a-z0-9_.]+", s.lower()) if t not in STOP and len(t) > 0]


def split_row(line):
    s = line.strip()
    if s.startswith("|"):
        s = s[1:]
    if s.endswith("|"):
        s = s[:-1]
    return [c.strip() for c in s.split("|")]


def is_sep(line):
    return bool(re.match(r"^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?\s*$", line))


def unitize(commit):
    """Units for ingestion and baselines: table rows as 'Header: cell' pairs, other lines as text.
    Each unit: doc, text, date (blame), row (dict header->cell or None)."""
    units = []
    for path in md_files(commit):
        txt = blob(commit, path)
        if len(txt) > 512 * 1024:
            continue
        lines = txt.split("\n")
        dates = blame_dates(commit, path)
        doc = os.path.basename(path)
        heading, hdr, fence = "", None, False
        for i, ln in enumerate(lines):
            d = dates[i] if i < len(dates) else dates[-1]
            if ln.strip().startswith("```"):
                fence = not fence
                continue
            m = re.match(r"^#{1,6}\s+(.*)$", ln)
            if m and not fence:
                heading, hdr = m.group(1).strip(), None
                continue
            if not ln.strip() or fence or ln.strip().startswith("<!--"):
                continue
            if ln.lstrip().startswith("|"):
                if is_sep(ln):
                    continue
                cells = split_row(ln)
                nxt = lines[i + 1] if i + 1 < len(lines) else ""
                if hdr is None and is_sep(nxt):
                    hdr = cells
                    continue
                if hdr is not None and len(cells) == len(hdr):
                    row = dict(zip(hdr, cells))
                    t = "%s :: %s :: %s" % (doc, heading, " | ".join("%s: %s" % (h, c) for h, c in zip(hdr, cells)))
                    units.append({"doc": doc, "path": path, "text": t, "date": d, "row": row, "heading": heading})
                    continue
            else:
                hdr = None
            if len(ln.strip()) < 12:
                continue
            units.append({"doc": doc, "path": path, "text": "%s :: %s :: %s" % (doc, heading, ln.strip()), "date": d, "row": None, "heading": heading})
    return units


def write_csv(units, path):
    with open(path, "w", newline="", encoding="utf-8") as f:
        w = csv.writer(f)
        w.writerow(["occurred_at", "text", "source", "kind", "tags"])
        for u in units:
            w.writerow([u["date"], u["text"], "doc:" + u["path"], "note", "realdata"])


# ---- MCP client -------------------------------------------------------------
class Brain:
    def __init__(self, exe, home, fake_home):
        env = dict(os.environ, KORE_SELF_HOME=home, HOME=fake_home, USERPROFILE=fake_home)
        env.pop("KORE_SELF_TOKEN", None)
        assert os.path.abspath(home).lower().find(".kore-self") < 0, "refusing real home"
        self.p = subprocess.Popen([exe, OWNER], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=env, text=True, encoding="utf-8", bufsize=1)
        self.n = 0
        self.rpc("initialize", {})

    def rpc(self, method, params):
        self.n += 1
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params}) + "\n")
        self.p.stdin.flush()
        return json.loads(self.p.stdout.readline())

    def call(self, tool, args):
        r = self.rpc("tools/call", {"name": tool, "arguments": args})["result"]
        t = r["content"][0]["text"]
        if r.get("isError"):
            return {"_error": t}
        try:
            return json.loads(t)
        except Exception:
            return {"_text": t}

    def close(self):
        try:
            self.p.stdin.close()
            self.p.wait(timeout=20)
        except Exception:
            self.p.kill()


def wilson(k, n, z=1.96):
    if n == 0:
        return (0.0, 0.0)
    p = k / n
    d = 1 + z * z / n
    c = p + z * z / (2 * n)
    h = z * math.sqrt(p * (1 - p) / n + z * z / (4 * n * n))
    return ((c - h) / d, (c + h) / d)


def boot_diff(a, b, B=4000, seed=7):
    """Paired bootstrap 95% CI of mean(a-b)."""
    rnd = random.Random(seed)
    d = [x - y for x, y in zip(a, b)]
    n = len(d)
    if n == 0:
        return (0, 0, 0)
    ms = sorted(sum(d[rnd.randrange(n)] for _ in range(n)) / n for _ in range(B))
    return (sum(d) / n, ms[int(0.025 * B)], ms[int(0.975 * B)])


_CACHE = os.environ.get("RD_CACHE", os.path.join(tempfile.gettempdir(), "rd_cache"))


def unitize_cached(commit):
    import pickle
    os.makedirs(_CACHE, exist_ok=True)
    f = os.path.join(_CACHE, "units_%s.pkl" % commit)
    if os.path.exists(f):
        return pickle.load(open(f, "rb"))
    u = unitize(commit)
    pickle.dump(u, open(f, "wb"))
    return u
