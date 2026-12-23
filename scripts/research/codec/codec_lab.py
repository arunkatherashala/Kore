import numpy as np, zlib, lzma, struct, time, sys, json

# ---------------- datasets ----------------
def datasets():
    rng = np.random.default_rng(20261223)
    D = {}
    N = 10**6; i = np.arange(N)
    p = rng.uniform(0, 2*np.pi, 3)
    x = (20 + 5*np.sin(2*np.pi*0.0013*i+p[0]) + 2*np.sin(2*np.pi*0.0037*i+p[1])
         + 1*np.sin(2*np.pi*0.011*i+p[2]) + rng.normal(0, 0.05, N))
    D['sensor_sines'] = (np.rint(x*1000).astype(np.int64), 1000, 'f8')
    p = rng.uniform(0, 2*np.pi, 2)
    x = (15 + 2e-5*i + np.cumsum(rng.normal(0, 1e-3, N)) + 8*np.sin(2*np.pi*i/1440+p[0])
         + 2*np.sin(2*np.pi*i/720+p[1]) + rng.normal(0, 0.05, N))
    D['sensor_drift_daily'] = (np.rint(x*1000).astype(np.int64), 1000, 'f8')
    st = np.rint(rng.normal(0, 2, N)).astype(np.int64); st[0] = 10000
    D['price_walk'] = (np.cumsum(st), 100, 'f8')
    inc = 1 + rng.poisson(4, N).astype(np.int64); inc[0] = 10**9
    D['counters'] = (np.cumsum(inc), 1, 'i8')
    n = 8000; t = np.arange(n)/8000.0; p = rng.uniform(0, 2*np.pi, 2)
    a = (6000*np.sin(2*np.pi*440*t) + 3000*np.sin(2*np.pi*880*t+p[0])
         + 1500*np.sin(2*np.pi*1320*t+p[1]) + rng.normal(0, 20, n))
    D['audio'] = (np.clip(np.rint(a), -32768, 32767).astype(np.int64), 1, 'i2')
    return D

def native(ints, scale, kind):
    if kind == 'f8':
        f = ints/float(scale)
        assert np.array_equal(np.rint(f*scale).astype(np.int64), ints)
        return f
    return ints.astype('<' + kind)

# ---------------- residual coders ----------------
def zz(r): return ((r << 1) ^ (r >> 63)).view(np.uint64)
def unzz(u):
    u = u.astype(np.uint64); return ((u >> np.uint64(1)).astype(np.int64)) ^ -((u & np.uint64(1)).astype(np.int64))

def varint_enc(u):
    n = len(u); cols = []; masks = []; prev_more = None
    for j in range(10):
        b = ((u >> np.uint64(7*j)) & np.uint64(0x7f)).astype(np.uint8)
        more = (u >> np.uint64(7*(j+1))) > 0
        cols.append(b | (more.astype(np.uint8) << 7))
        masks.append(np.ones(n, bool) if j == 0 else prev_more)
        prev_more = more
    M = np.stack(cols, 1); K = np.stack(masks, 1)
    return M[K].tobytes()
def varint_dec(buf, n):
    b = np.frombuffer(buf, np.uint8)
    ends = np.flatnonzero(b < 128)
    assert len(ends) == n
    starts = np.concatenate([[0], ends[:-1]+1])
    gid = np.repeat(np.arange(n), ends-starts+1)
    pos = np.arange(len(b)) - starts[gid]
    v = (b & 0x7f).astype(np.uint64) << (np.uint64(7)*pos.astype(np.uint64))
    return np.add.reduceat(v, starts)

RB = 256
def rice_cost(u):  # bit cost of adaptive Rice, vectorised (padding overcounts slightly)
    n = len(u); nb = -(-n//RB); pad = np.zeros(nb*RB, np.uint64); pad[:n] = u
    M = pad.reshape(nb, RB); best = None
    for k in range(0, 40):
        c = (M >> np.uint64(k)).sum(1).astype(np.int64) + (RB*(1+k))
        best = c if best is None else np.minimum(best, c)
    return int(best.sum()) + 6*nb
def rice_enc(u):
    out = []; ul = u.tolist(); n = len(ul)
    for s in range(0, n, RB):
        blk = ul[s:s+RB]
        k = min(range(0, 40), key=lambda k: sum(v >> k for v in blk) + len(blk)*(1+k))
        out.append(format(k, '06b')); mask = (1 << k)-1
        for v in blk:
            out.append('1'*(v >> k) + '0' + (format(v & mask, '0%db' % k) if k else ''))
    s = ''.join(out); nbits = len(s); s += '0'*((-nbits) % 8)
    return struct.pack('<Q', nbits) + (int(s, 2).to_bytes(len(s)//8, 'big') if s else b'')
def rice_dec(buf, n):
    nbits = struct.unpack('<Q', buf[:8])[0]; pad = (-nbits) % 8
    s = bin(int.from_bytes(buf[8:], 'big'))[2:].zfill(nbits+pad)
    pos = 0; out = []
    for st in range(0, n, RB):
        k = int(s[pos:pos+6], 2); pos += 6
        for _ in range(min(RB, n-st)):
            e = s.find('0', pos); q = e-pos; pos = e+1
            r = int(s[pos:pos+k], 2) if k else 0; pos += k
            out.append((q << k) | r)
    return np.array(out, np.uint64)

def res_enc(r, force=None):
    u = zz(r.astype(np.int64))
    za = zlib.compress(varint_enc(u), 6)
    if force != 'z' and (force == 'r' or rice_cost(u)//8 < len(za)*1.02):
        ri = rice_enc(u)
        if len(ri) < len(za) or force == 'r': return b'R' + ri
    return b'Z' + za
def res_dec(buf, n):
    if buf[:1] == b'Z': return unzz(varint_dec(zlib.decompress(buf[1:]), n))
    return unzz(rice_dec(buf[1:], n))
def res_size_fast(r):
    u = zz(r.astype(np.int64))
    return 1 + min(len(zlib.compress(varint_enc(u), 6)), rice_cost(u)//8 + 8)

# ---------------- gorilla ----------------
def gor_enc(f):
    bits = f.astype('<f8').view(np.uint64).tolist()
    out = [format(bits[0], '064b')]; prev = bits[0]; pl = pt = None
    for v in bits[1:]:
        x = v ^ prev; prev = v
        if x == 0: out.append('0'); continue
        lead = min(64 - x.bit_length(), 31); trail = (x & -x).bit_length() - 1
        if pl is not None and lead >= pl and trail >= pt:
            m = 64-pl-pt; out.append('10' + format(x >> pt, '0%db' % m))
        else:
            m = 64-lead-trail; pl, pt = lead, trail
            out.append('11' + format(lead, '05b') + format(m & 63, '06b') + format(x >> trail, '0%db' % m))
    s = ''.join(out); nb = len(s); s += '0'*((-nb) % 8)
    return struct.pack('<QQ', len(bits), nb) + int(s, 2).to_bytes(len(s)//8, 'big')
def gor_dec(buf):
    n, nb = struct.unpack('<QQ', buf[:16]); pad = (-nb) % 8
    s = bin(int.from_bytes(buf[16:], 'big'))[2:].zfill(nb+pad)
    prev = int(s[:64], 2); pos = 64; res = [prev]; pl = pt = 0
    for _ in range(n-1):
        if s[pos] == '0': pos += 1; res.append(prev); continue
        if s[pos+1] == '1':
            lead = int(s[pos+2:pos+7], 2); m = int(s[pos+7:pos+13], 2) or 64; pos += 13
            pl = lead; pt = 64-lead-m
        else:
            m = 64-pl-pt; pos += 2
        x = int(s[pos:pos+m], 2) << pt; pos += m
        prev ^= x; res.append(prev)
    return np.array(res, np.uint64).view('<f8')

# ---------------- polynomial predictor ----------------
def poly_enc(x, k):
    ds = [x]
    for _ in range(k): ds.append(np.diff(ds[-1]))
    heads = struct.pack('<%dq' % k, *[int(d[0]) for d in ds[:k]])
    return heads + res_enc(ds[k])
def poly_dec(buf, n, k):
    heads = struct.unpack('<%dq' % k, buf[:8*k])
    d = res_dec(buf[8*k:], n-k)
    for j in range(k-1, -1, -1):
        d = np.concatenate([[heads[j]], heads[j] + np.cumsum(d)]).astype(np.int64)
    return d

# ---------------- fourier model ----------------
def model_from(idx, qre, qim, scale, n):
    X = np.zeros(n//2+1, complex)
    X[idx] = (qre.astype(np.float64) + 1j*qim.astype(np.float64)) * float(scale)
    return np.rint(np.fft.irfft(X*n, n=n)).astype(np.int64)
def fourier_fit(x, B, K):
    n = len(x); I = []; R = []; Q = []; S = []; model = np.empty(n, np.int64)
    for s in range(0, n, B):
        seg = x[s:s+B].astype(np.float64); L = len(seg)
        X = np.fft.rfft(seg)/L; nbin = len(X)
        if K >= nbin: idx = np.arange(nbin)
        else: idx = np.sort(np.argpartition(-np.abs(X), K-1)[:K])
        if len(idx) < K:  # constant K per block (fixed format); pad with unused bins (zero coef) or repeat bin 0
            idx = np.concatenate([idx, np.zeros(K-len(idx), idx.dtype)])
            c = np.concatenate([X[idx[:nbin]], np.zeros(K-nbin, complex)]) if False else None
        c = X[idx]
        if len(idx) > len(set(idx.tolist())):  # duplicate padding entries carry zero
            seen = set(); keep = []
            for j, v in enumerate(idx.tolist()):
                keep.append(v not in seen); seen.add(v)
            c = np.where(np.array(keep), c, 0)
        m = max(np.abs(c.real).max(), np.abs(c.imag).max())
        sc = np.float32(m/32767 if m > 0 else 1.0)
        qre = np.rint(c.real/float(sc)).astype(np.int16); qim = np.rint(c.imag/float(sc)).astype(np.int16)
        I.append(idx.astype(np.uint16)); R.append(qre); Q.append(qim); S.append(sc)
        model[s:s+L] = model_from_dup(idx.astype(np.int64), qre, qim, sc, L)
    return (np.concatenate(I), np.concatenate(R), np.concatenate(Q), np.array(S, np.float32)), model
def model_from_dup(idx, qre, qim, scale, n):
    X = np.zeros(n//2+1, complex)
    np.add.at(X, idx, (qre.astype(np.float64) + 1j*qim.astype(np.float64)) * float(scale))
    return np.rint(np.fft.irfft(X*n, n=n)).astype(np.int64)
def four_enc(x, B, K, params=None, model=None):
    if params is None: params, model = fourier_fit(x, B, K)
    I, R, Q, S = params
    hdr = struct.pack('<QII', len(x), B, K)
    return hdr + S.tobytes() + I.astype('<u2').tobytes() + R.astype('<i2').tobytes() + Q.astype('<i2').tobytes() + res_enc(x - model)
def four_dec(buf):
    n, B, K = struct.unpack('<QII', buf[:16]); nb = -(-n//B); o = 16
    S = np.frombuffer(buf, '<f4', nb, o); o += 4*nb
    I = np.frombuffer(buf, '<u2', nb*K, o); o += 2*nb*K
    R = np.frombuffer(buf, '<i2', nb*K, o); o += 2*nb*K
    Q = np.frombuffer(buf, '<i2', nb*K, o); o += 2*nb*K
    model = np.empty(n, np.int64)
    for b in range(nb):
        L = min(B, n-b*B); sl = slice(b*K, (b+1)*K)
        model[b*B:b*B+L] = model_from_dup(I[sl].astype(np.int64), R[sl], Q[sl], S[b], L)
    return res_dec(buf[o:], n) + model

# ---------------- harness ----------------
def timed(f, *a):
    t = time.perf_counter(); r = f(*a); return r, time.perf_counter()-t

def run(name, ints, scale, kind, out):
    n = len(ints); nat = native(ints, scale, kind); rawb = nat.nbytes; rows = []
    def rec(cname, enc, dec, check):
        blob, te = timed(enc); res, td = timed(dec, blob); assert check(res), cname
        rows.append(dict(ds=name, codec=cname, bpv=len(blob)/n, enc_mbs=rawb/te/1e6, dec_mbs=rawb/td/1e6))
        print('%-20s %-22s %8.4f B/val  enc %6.1f dec %6.1f MB/s' % (name, cname, len(blob)/n, rawb/te/1e6, rawb/td/1e6), file=out, flush=True)
    rb = nat.tobytes()
    rec('raw_zlib6', lambda: zlib.compress(rb, 6), lambda b: zlib.decompress(b), lambda r: r == rb)
    rec('raw_lzma', lambda: lzma.compress(rb), lambda b: lzma.decompress(b), lambda r: r == rb)
    f64 = ints.astype(np.float64) if kind != 'f8' else nat
    rec('gorilla_xor', lambda: gor_enc(f64), gor_dec, lambda r: np.array_equal(r.view(np.uint64), f64.view(np.uint64)))
    for k in (1, 2, 3, 4):
        rec('poly_%d' % k, lambda: poly_enc(ints, k), lambda b: poly_dec(b, n, k), lambda r: np.array_equal(r, ints))
    best = None; grid = []
    for B in (512, 1024, 2048, 4096, 1440):
        for K in (2, 4, 8, 16, 32):
            params, model = fourier_fit(ints, B, K)
            nb = -(-n//B)
            est = 16 + 4*nb + 6*K*nb + res_size_fast(ints-model)
            grid.append((B, K, est/n))
            if best is None or est < best[0]: best = (est, B, K, params, model)
    _, B, K, params, model = best
    print('%s fourier grid best B=%d K=%d; grid (B/K:bpv): %s' % (name, B, K, ' '.join('%d/%d:%.3f' % g for g in grid)), file=out, flush=True)
    rec('fourier_B%d_K%d' % (B, K), lambda: four_enc(ints, B, K, params, model), four_dec, lambda r: np.array_equal(r, ints))
    return rows

if __name__ == '__main__':
    only = sys.argv[1:]; allrows = []
    log = open('results_log.txt', 'a')
    for name, (ints, scale, kind) in datasets().items():
        if only and name not in only: continue
        allrows += run(name, ints, scale, kind, log)
    json.dump(allrows, open('results_%s.json' % ('_'.join(only) or 'all'), 'w'))
