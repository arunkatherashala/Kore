"""Exit tests E1-E5 of docs/FFT_SQL.md. python -I scripts/fft_sql_check.py --target TARGET_DIR"""
import argparse, math, os, sys, tempfile, time, statistics
HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, ".."))
sys.path.insert(0, os.path.join(ROOT, "kore-ffi", "bindings", "python"))
import numpy as np

ap = argparse.ArgumentParser()
ap.add_argument("--target", required=True)
ap.add_argument("--big", type=int, default=1_000_000)
args = ap.parse_args()
import kore
lib = os.path.join(args.target, "release", "kore_ffi.dll" if os.name == "nt" else "libkore_ffi.so")
S = kore.KoreSession(lib_path=lib)
rng = np.random.RandomState(2026)
tmp = tempfile.mkdtemp(prefix="fftchk_")
fails = []
def check(cond, msg):
    if not cond:
        fails.append(msg); print("FAIL", msg)

LENS = [1, 2, 3, 4, 5, 7, 8, 16, 31, 64, 100, 127, 128, 1000, 1024, 4096, 10007]
def make(kind, n):
    if kind == "constant": return np.full(n, 3.25)
    if kind == "impulse":
        x = np.zeros(n); x[n // 3] = 2.5; return x
    j = np.arange(n)
    if kind == "sinusoid":
        return 1.5 * np.sin(2 * np.pi * 0.0625 * j + 0.3) + 0.8 * np.cos(2 * np.pi * 0.21 * j) + 0.4 * np.sin(2 * np.pi * 0.37 * j + 1.1) + 10.0
    return rng.standard_normal(n)
series = []
for n in LENS:
    for kind in ("constant", "impulse", "sinusoid", "noise"):
        series.append((len(series), kind, n, make(kind, n)))
rows = []
for g, kind, n, x in series:
    perm = rng.permutation(n)
    for t in perm: rows.append((g, int(t), float(x[t])))
order = rng.permutation(len(rows))
path = os.path.join(tmp, "s.csv")
with open(path, "w") as f:
    f.write("g,t,x\n")
    for i in order:
        g, t, x = rows[i]; f.write(f"{g},{t},{x!r}\n")
S.load_csv("s", path)

def sel(g, sql_cols):
    r = S.query_rows(f"SELECT {sql_cols} FROM s WHERE g = {g}")
    return r[0]
RATE = 250.0
skipped = 0; compared = 0; maxerr = 0.0
ref = {}
for g, kind, n, x in series:
    X = np.fft.rfft(x); M = np.abs(X); peak = M.max() if M.max() > 0 else 1.0
    nb = len(M)
    if n <= 100: ks = list(range(nb))
    else:
        ks = sorted(set([0, 1, 2, n // 4, n // 2, int(np.argmax(M))] + list(rng.randint(0, nb, 16))))
    cols = ", ".join(f"FFT_MAG(x ORDER BY t, {k})" for k in ks)
    cols += f", FFT_MAG(x ORDER BY t, {n // 2 + 1}), DOMINANT_FREQ(x ORDER BY t), DOMINANT_FREQ(x ORDER BY t, {RATE}), SPECTRAL_ENERGY(x ORDER BY t)"
    r = sel(g, cols)
    for k, v in zip(ks, r[:len(ks)]):
        err = abs(v - M[k]) / peak; maxerr = max(maxerr, err); compared += 1
        check(err <= 1e-9, f"E1 g={g} {kind} n={n} k={k} err={err:.2e}")
    check(r[len(ks)] is None, f"E1 out-of-range k not NULL g={g}")
    d1, d2, en = r[len(ks) + 1], r[len(ks) + 2], r[len(ks) + 3]
    # E2
    if n < 2 or kind == "constant":
        check(d1 is None and d2 is None, f"E2 expected NULL g={g} {kind} n={n} got {d1},{d2}")
    else:
        m = M[1:]; srt = np.sort(m)[::-1]
        if len(srt) > 1 and srt[0] - srt[1] <= 1e-6 * srt[0]: skipped += 1
        else:
            kk = int(np.argmax(m)) + 1
            check(d1 is not None and abs(d1 - kk / n) <= 1e-12 * max(1, kk / n), f"E2 g={g} {kind} n={n} {d1} vs {kk / n}")
            check(d2 is not None and abs(d2 - kk * RATE / n) <= 1e-12 * max(1, kk * RATE / n), f"E2r g={g} {kind} n={n}")
    # E3
    tot = float((x * x).sum())
    nump = (M[0] ** 2 + sum((1 if (n % 2 == 0 and k == n // 2) else 2) * M[k] ** 2 for k in range(1, nb))) / n
    check(abs(en - tot) <= 1e-9 * tot, f"E3 parseval g={g} {en} vs {tot}")
    check(abs(en - nump) <= 1e-9 * max(tot, 1e-300), f"E3 numpy g={g}")
    ref[g] = (r[len(ks)], d1, en)
print(f"E1 compared {compared} bins over {len(series)} series, max rel-to-peak err {maxerr:.2e}; E2 skipped ties {skipped}")

# E4 GROUP BY
gb = S.query_rows("SELECT g, FFT_MAG(x ORDER BY t, 3), DOMINANT_FREQ(x ORDER BY t), SPECTRAL_ENERGY(x ORDER BY t) FROM s GROUP BY g ORDER BY g")
check(len(gb) == len(series), f"E4 rows {len(gb)}")
for (g, kind, n, x), row in zip(series, gb):
    check(row[0] == g, "E4 group id")
    M = np.abs(np.fft.rfft(x)); pk = M.max() if M.max() > 0 else 1.0
    exp = M[3] if 3 < len(M) else None
    if exp is None: check(row[1] is None, f"E4 k=3 NULL g={g}")
    else: check(row[1] is not None and abs(row[1] - exp) <= 1e-9 * pk, f"E4 g={g}")
    check(abs(row[3] - float((x * x).sum())) <= 1e-9 * float((x * x).sum()), f"E4 energy g={g}")
    check(row[2] == ref[g][1] or abs(row[2] - ref[g][1]) < 1e-15, f"E4 dom g={g}")
# NULL rule, empty, errors
S.load_table("nl", [{"g": 1, "t": 1, "x": 1.0}, {"g": 1, "t": 2, "x": None}, {"g": 1, "t": None, "x": 9.0}, {"g": 1, "t": 3, "x": 3.0}, {"g": 2, "t": 1, "x": None}, {"g": 3, "t": 5, "x": -4.0}])
r = dict((a, (b, c, d)) for a, b, c, d in S.query_rows("SELECT g, FFT_MAG(x ORDER BY t, 0), FFT_MAG(x ORDER BY t, 1), SPECTRAL_ENERGY(x ORDER BY t) FROM nl GROUP BY g"))
check(abs(r[1][0] - 4.0) < 1e-12 and abs(r[1][1] - 2.0) < 1e-12 and abs(r[1][2] - 10.0) < 1e-12, f"NULL rule {r[1]}")
check(r[2] == (None, None, None), f"all-NULL group {r[2]}")
check(r[3][0] == 4.0 and r[3][1] is None and r[3][2] == 16.0, f"n=1 {r[3]}")
e = S.query_rows("SELECT FFT_MAG(x ORDER BY t, 0) FILTER (WHERE x > 100) FROM nl")
check(e[0][0] is None, f"empty FILTER {e}")
for bad in ["SELECT FFT_MAG(x) FROM nl", "SELECT FFT_MAG(x ORDER BY t, -1) FROM nl", "SELECT DOMINANT_FREQ(x ORDER BY t, 0) FROM nl",
            "SELECT FFT_MAG(x ORDER BY t DESC) FROM nl"]:
    try: S.query_rows(bad); check(False, f"no error: {bad}")
    except Exception: pass
print("E4/NULL/error checks done")

# E5 speed
N = args.big
xb = np.round(rng.standard_normal(N), 12)  # written in fixed notation (no exponents)
pb = os.path.join(tmp, "big.csv")
tt = np.arange(N); sh = rng.permutation(N)
with open(pb, "w") as f:
    f.write("t,x\n"); f.write("\n".join(f"{t},{v:.12f}" for t, v in zip(tt, xb))); f.write("\n")
S.load_csv("big", pb)
with open(os.path.join(tmp, "bigs.csv"), "w") as f:
    f.write("t,x\n"); f.write("\n".join(f"{t},{xb[t]:.12f}" for t in sh)); f.write("\n")
S.load_csv("bigs", os.path.join(tmp, "bigs.csv"))
def med(fn, reps=5):
    fn(); ts = []
    for _ in range(reps):
        a = time.perf_counter(); fn(); ts.append(time.perf_counter() - a)
    return statistics.median(ts)
tq = med(lambda: S.query_rows("SELECT FFT_MAG(x ORDER BY t, 5) FROM big"))
tqs = med(lambda: S.query_rows("SELECT FFT_MAG(x ORDER BY t, 5) FROM bigs"))
tsum = med(lambda: S.query_rows("SELECT SUM(x) FROM big"))
tnp = med(lambda: np.fft.rfft(xb))
v = S.query_rows("SELECT FFT_MAG(x ORDER BY t, 5) FROM big")[0][0]
check(abs(v - abs(np.fft.rfft(xb)[5])) <= 1e-9 * np.abs(np.fft.rfft(xb)).max(), "E5 value")
check(tq < 2.0, f"E5 gate: {tq:.3f}s >= 2s")
print(f"E5 n={N}: FFT_MAG sorted {tq*1000:.1f} ms, shuffled t {tqs*1000:.1f} ms, SUM(x) scan {tsum*1000:.1f} ms, numpy rfft {tnp*1000:.1f} ms; ratio sorted/numpy {tq/tnp:.1f}x (target <=5x {'MET' if tq/tnp <= 5 else 'NOT MET'})")
print("RESULT", "PASS" if not fails else f"FAIL ({len(fails)})")
sys.exit(1 if fails else 0)
