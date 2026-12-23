import sys, os; sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import numpy as np, codec_lab as c
rng = np.random.default_rng(1)
x = np.cumsum(rng.integers(-5, 6, 3000)).astype(np.int64) + int(1e9)
for k in (1, 2, 3, 4):
    assert np.array_equal(c.poly_dec(c.poly_enc(x, k), len(x), k), x)
f = x/100.0; f[5:50] = f[4]
assert np.array_equal(c.gor_dec(c.gor_enc(f)).view(np.uint64), f.view(np.uint64))
r = rng.integers(-100000, 100000, 1000); r[3] = -2**40
for fo in 'zr':
    assert np.array_equal(c.res_dec(c.res_enc(r, fo), 1000), r)
t = np.rint(1000*np.sin(np.arange(5000)*0.05) + rng.normal(0, 5, 5000)).astype(np.int64)
assert np.array_equal(c.four_dec(c.four_enc(t, 1024, 8)), t)
t2 = t[:70]
assert np.array_equal(c.four_dec(c.four_enc(t2, 64, 40)), t2)
print('ok')
