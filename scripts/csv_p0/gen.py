"""Generate the synthetic CSV P0 test file (no real data).

usage: python -I gen.py OUT.csv [--clean]
--clean: no quoted values and no malformed rows (old reader can parse it), for
the old-vs-new identity check.
Writes OUT.csv and prints counts.
"""
import random, sys

out = sys.argv[1]
clean = "--clean" in sys.argv
N = 550_000
rnd = random.Random(20261209)

COLS = ["id", "code_zip", "code_state", "code_x", "ts_created", "ts_updated",
        "amount", "price", "rate", "balance", "qty", "units", "big",
        "name", "note", "category", "status", "flag", "city", "score",
        "region", "sku", "descr", "email", "all_empty"]
assert len(COLS) == 25

cats = ["Grocery", "Electronics", "Toys", "Garden", "Books", "Music", "Auto",
        "Health", "Beauty", "Sports", "Office", "Pets"]
stats = ["open", "closed", "pending", "void", "hold"]
regions = ["North", "South", "East", "West"]
cities = [f"City{i:04d}" for i in range(1500)]
words = ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf",
         "hotel", "india", "juliet", "kilo", "lima", "mike", "november"]
first = ["Ann", "Bob", "Cara", "Dan", "Eve", "Finn", "Gail", "Hugo", "Ivy", "Jon"]
last = ["Smith", "Lee", "Patel", "Garcia", "Kim", "Brown", "Nguyen", "Lopez"]

quoted_name_rows = set() if clean else set(rnd.sample(range(N), 250))
multiline_rows = set() if clean else set(rnd.sample(range(N), 30))
malformed_rows = set() if clean else set(rnd.sample(range(1000, N), 30)) - quoted_name_rows - multiline_rows
xo_rows = set(rnd.sample(range(1000, N), 40))


def ts(r):
    y = rnd.randint(2015, 2025); mo = rnd.randint(1, 12); d = rnd.randint(1, 28)
    return f"{y:04d}-{mo:02d}-{d:02d} {rnd.randint(0,23):02d}:{rnd.randint(0,59):02d}:{rnd.randint(0,59):02d}.000"


def emp(p=0.01):
    return rnd.random() < p


def q(s):
    return '"' + s.replace('"', '""') + '"'


n_quoted = n_multi = n_bad = 0
with open(out, "w", newline="", encoding="utf-8") as f:
    f.write(",".join(COLS) + "\n")
    for i in range(N):
        v = []
        v.append("" if emp(0.0005) else str(i))
        v.append("" if emp() else f"{rnd.randint(0, 99999):05d}")
        v.append("" if emp() else f"{rnd.randint(1, 56):02d}")
        v.append("" if emp() else ("XO" if i in xo_rows else str(rnd.randint(100, 999))))
        v.append("" if emp() else ts(i))
        v.append("" if emp() else ts(i))
        v.append("" if emp() else f"{rnd.uniform(-5000, 5000):.2f}")
        v.append("" if emp() else f"{rnd.uniform(0, 999):.4f}")
        v.append("" if emp() else repr(rnd.random()))
        v.append("" if emp() else f"{rnd.uniform(-1e7, 1e7):.3f}")
        v.append("" if emp() else str(rnd.randint(-50, 5000)))
        v.append("" if emp() else str(rnd.randint(0, 100)))
        v.append("" if emp() else str(rnd.randint(-2**62, 2**62)))
        if i in quoted_name_rows:
            v.append(q(f"{rnd.choice(last)}, {rnd.choice(first)}")); n_quoted += 1
        else:
            v.append("" if emp() else f"{rnd.choice(first)} {rnd.choice(last)}")
        if i in multiline_rows:
            v.append(q(f'line one {i}\nsaid "hi", then\nline "three"')); n_multi += 1
        else:
            v.append("" if emp() else " ".join(rnd.choice(words) for _ in range(rnd.randint(1, 3))))
        v.append("" if emp() else rnd.choice(cats))
        v.append("" if emp() else rnd.choice(stats))
        v.append("" if emp() else rnd.choice(["true", "false"]))
        v.append("" if emp() else rnd.choice(cities))
        v.append("" if emp() else f"{rnd.gauss(50, 15):.6f}")
        v.append("" if emp() else rnd.choice(regions))
        v.append("" if emp() else f"SKU-{rnd.randint(0, 10**7):07d}")
        v.append("" if emp() else " ".join(rnd.choice(words) for _ in range(rnd.randint(1, 3))))
        v.append("" if emp() else f"user{rnd.randint(0, 10**6)}@ex.com")
        v.append("")  # all_empty
        if i in malformed_rows:
            v = v[:rnd.randint(5, 20)]; n_bad += 1
        f.write(",".join(v) + "\n")

print(f"rows={N} quoted_names={n_quoted} multiline={n_multi} malformed_short={n_bad} xo={len(xo_rows)}")
