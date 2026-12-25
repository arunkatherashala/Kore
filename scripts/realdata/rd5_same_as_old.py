"""Exit test 8 of docs/RECALL_R5.md: `ranking: "v3"` of the new binary against the old binary, same ids and scores.
Usage: rd5_same_as_old.py OLD_EXE NEW_EXE QUESTIONS.json"""
import sys, os; sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import json, shutil, tempfile
import rd_common as c, rd5_run as r5

got = []
qs = json.load(open(sys.argv[3]))
for exe, kw in ((sys.argv[1], {}), (sys.argv[2], {"ranking": "v3"})):
    home, fake = tempfile.mkdtemp(prefix="rd5_home_"), tempfile.mkdtemp(prefix="rd5_fake_")
    os.makedirs(os.path.join(home, c.OWNER))
    b = c.Brain(exe, home, fake)
    try:
        r5.ingest(b, home, r5.units("dev", r5.PAIRS["dev"][0]), "t0")
        got.append([[(x["event_id"], x["score"]) for x in r5.brain(b, q, mode=m, **kw)["results"]] for q in qs for m in ("hybrid", "bm25")])
    finally:
        b.close(); shutil.rmtree(home, ignore_errors=True); shutil.rmtree(fake, ignore_errors=True)
print("identical result lists: %d of %d" % (sum(a == b for a, b in zip(*got)), len(got[0])))
