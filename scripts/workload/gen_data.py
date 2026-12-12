"""Synthetic financial-reporting workload data (docs/WORKLOAD_BENCH.md). Seeded, deterministic, synthetic only.

    python -I scripts/workload/gen_data.py --out DIR [--seed 20261211] [--scale 1.0]

Tables (Parquet, written under DIR/<table>/):
  holidays          (holiday_date)                                      ~10 per year 2019..2026
  calendar          (cal_date, is_business_day, is_month_end)           every calendar day 2019-12-01..2026-06-30
  accounts          200,000 accounts with lookup keys, open/close dates and an end balance (end_units)
  securities        20,000 securities with lookup keys
  12 lookup tables  account_type, branch, advisor, region, currency, risk_level, product, status,
                    security_type, sector, exchange, country (a few keys deliberately missing -> LEFT JOIN NULLs)
  account_validity  1-3 contiguous validity intervals per account (2 % of accounts with a gap), last ends 9999-12-31
  daily_values      one row per account per business day open..2026-06-30 (~16 M rows); Hive partitioned
                    DIR/daily_values/bucket=<account_id % 256>/year=<yyyy>/part-0.parquet, sorted by (account, date)
  positions         (account, security, pos_date, feed_id) per calendar day 2026-06-17..2026-06-30 (~8.8 M rows)
  prices            close per (security, business day) 2025-07-01..2026-06-30, 3 % extra random gaps, 1 % of
                    securities without any price, 2 % listed late (~4.7 M rows)
  transactions      ~1.6 M transaction ids x 1-3 load_date versions (~2.4 M rows), 5 % of last versions tombstoned
  src_custodian / src_ledger / src_manual   three overlapping sources of (account, security, as_of_date) rows
"""
import argparse
import datetime as dt
import os

import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq

AS_OF = np.datetime64("2026-06-30")
CAL_START = np.datetime64("2019-12-01")
N_BUCKETS = 256


def holidays():
    out = []
    for y in range(2019, 2027):
        def nth(month, weekday, n):  # n-th weekday (0 = Monday) of month; n = -1: last
            if n > 0:
                d = dt.date(y, month, 1)
                d += dt.timedelta((weekday - d.weekday()) % 7 + 7 * (n - 1))
                return d
            d = dt.date(y + (month == 12), month % 12 + 1, 1) - dt.timedelta(1)
            return d - dt.timedelta((d.weekday() - weekday) % 7)
        out += [dt.date(y, 1, 1), nth(1, 0, 3), nth(2, 0, 3), nth(5, 0, -1), dt.date(y, 6, 19), dt.date(y, 7, 4),
                nth(9, 0, 1), nth(11, 3, 4), dt.date(y, 12, 25)]
    return np.array(sorted(set(out)), dtype="datetime64[D]")


def write(out, name, cols, files=1):
    d = os.path.join(out, name)
    os.makedirs(d, exist_ok=True)
    t = pa.table(cols)
    n = t.num_rows
    for i in range(files):
        lo, hi = n * i // files, n * (i + 1) // files
        pq.write_table(t.slice(lo, hi - lo), os.path.join(d, f"part-{i}.parquet"), row_group_size=1 << 20)
    print(f"  {name:18} {n:>11,} rows", flush=True)
    return t


def segments(starts, ends):
    """For half-open index ranges [starts[i], ends[i]): (owner index per element, element index)."""
    lens = ends - starts
    owner = np.repeat(np.arange(len(starts)), lens)
    first = np.repeat(np.cumsum(lens) - lens, lens)
    return owner, starts[owner] + (np.arange(lens.sum()) - first)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("--seed", type=int, default=20261211)
    ap.add_argument("--scale", type=float, default=1.0, help="multiplies the account / transaction counts")
    a = ap.parse_args()
    rng = np.random.default_rng(a.seed)
    out = a.out
    os.makedirs(out, exist_ok=True)
    n_acc = int(200_000 * a.scale)
    n_sec = 20_000

    hol = holidays()
    write(out, "holidays", {"holiday_date": pa.array(hol)})
    cal = np.arange(CAL_START, AS_OF + 1)
    is_hol = np.isin(cal, hol)
    wd = (cal.astype("int64") + 3) % 7  # 0 = Monday (1970-01-01 was a Thursday)
    is_bd = (wd < 5) & ~is_hol
    is_me = np.append(cal[1:].astype("datetime64[M]") != cal[:-1].astype("datetime64[M]"), True)
    write(out, "calendar", {"cal_date": pa.array(cal), "is_business_day": is_bd, "is_month_end": is_me})
    bdays = cal[is_bd]

    # ---- lookups
    lk = {"account_type": 8, "branch": 500, "advisor": 5000, "region": 12, "currency": 10, "risk_level": 5,
          "product": 40, "status": 4, "security_type": 15, "sector": 11, "exchange": 9, "country": 30}
    for name, n in lk.items():
        ids = np.arange(1, n + 1)
        if n >= 30:  # a few keys missing from the lookup -> LEFT JOIN gives NULL
            ids = ids[rng.random(n) > 0.02]
        cols = {f"{name}_id": ids, f"{name}_name": [f"{name}_{i:05d}" for i in ids],
                f"{name}_rank": rng.integers(1, 100, len(ids))}
        if name == "currency":
            cols["fx_rate"] = np.round(rng.uniform(0.5, 1.5, len(ids)), 6)
        write(out, name, cols)

    # ---- accounts
    acc = np.sort(rng.choice(98_999_999, size=n_acc, replace=False) + 1_000_000).astype(np.int64)
    old = rng.random(n_acc) < 0.03
    bd_lo_old = np.searchsorted(bdays, np.datetime64("2020-01-02"))
    bd_hi_old = np.searchsorted(bdays, np.datetime64("2021-06-30"))
    bd_lo_new = np.searchsorted(bdays, np.datetime64("2026-02-01"))
    bd_hi_new = np.searchsorted(bdays, np.datetime64("2026-06-15"))
    open_idx = np.where(old, rng.integers(bd_lo_old, bd_hi_old, n_acc), rng.integers(bd_lo_new, bd_hi_new, n_acc))
    open_date = bdays[open_idx]
    closed = rng.random(n_acc) < 0.04
    close_date = np.where(closed, AS_OF - rng.integers(0, 10, n_acc).astype("timedelta64[D]"), np.datetime64("NaT"))
    close_date = np.where(closed & (close_date < open_date), open_date, close_date)
    end_units = np.round(rng.gamma(2.0, 500.0, n_acc), 4)
    acc_cols = {"account_id": acc,
                "account_type_id": rng.integers(1, 9, n_acc), "branch_id": rng.integers(1, 501, n_acc),
                "advisor_id": rng.integers(1, 5001, n_acc), "region_id": rng.integers(1, 13, n_acc),
                "currency_id": rng.integers(1, 11, n_acc), "risk_level_id": rng.integers(1, 6, n_acc),
                "product_id": rng.integers(1, 41, n_acc), "status_id": rng.integers(1, 5, n_acc),
                "open_date": pa.array(open_date),
                "close_date": pa.array(close_date, mask=np.isnat(close_date)), "end_units": end_units}
    write(out, "accounts", acc_cols)

    # ---- securities
    sec = np.arange(1, n_sec + 1, dtype=np.int64) * 7 + 100_000
    write(out, "securities", {"security_id": sec, "security_type_id": rng.integers(1, 16, n_sec),
                              "sector_id": rng.integers(1, 12, n_sec), "exchange_id": rng.integers(1, 10, n_sec),
                              "country_id": rng.integers(1, 31, n_sec),
                              "ticker": [f"S{i:06d}" for i in range(n_sec)]})

    # ---- account validity intervals
    k = rng.integers(1, 4, n_acc)
    owner = np.repeat(np.arange(n_acc), k)
    pos_in = np.arange(len(owner)) - np.repeat(np.cumsum(k) - k, k)
    span = (AS_OF - open_date[owner]).astype(np.int64)
    cut = np.where(pos_in == 0, 0, (span * pos_in // k[owner]).clip(1, None))
    vfrom = open_date[owner] + cut.astype("timedelta64[D]")
    vfrom = np.where(pos_in == 0, np.datetime64("2019-12-31"), vfrom)
    nxt = np.append(vfrom[1:], np.datetime64("9999-12-31"))
    last = np.append(owner[1:] != owner[:-1], True)
    gap = (rng.random(len(owner)) < 0.02).astype(np.int64) * 5
    vto = np.where(last, np.datetime64("9999-12-31"), nxt - (1 + gap).astype("timedelta64[D]"))
    write(out, "account_validity", {"account_id": acc[owner], "valid_from": pa.array(vfrom), "valid_to": pa.array(vto),
                                    "advisor_id": rng.integers(1, 5001, len(owner))})

    # ---- daily values (partitioned)
    end_idx = np.searchsorted(bdays, AS_OF, side="right")
    ow, bi = segments(open_idx, np.full(n_acc, end_idx))
    n = len(ow)
    r = np.round(rng.normal(0.0003, 0.01, n), 8)
    first = np.append(True, ow[1:] != ow[:-1])
    lg = np.log1p(r)
    cs = np.cumsum(lg)
    base_cs = np.repeat(cs[first] - lg[first], np.diff(np.append(np.flatnonzero(first), n)))
    mv = np.round(rng.lognormal(11, 1.2, n_acc)[ow] * np.exp(cs - base_cs), 2)
    flow = np.where(rng.random(n) < 0.05, np.round(rng.normal(0, 5000, n), 2), 0.0)
    rep = np.where(rng.random(n) < 0.3, np.nan, mv)
    vdate = bdays[bi]
    accid = acc[ow]
    bucket = accid % N_BUCKETS
    year = vdate.astype("datetime64[Y]").astype(np.int64) + 1970
    order = np.lexsort((vdate, accid, year, bucket))
    dv = os.path.join(out, "daily_values")
    tbl = pa.table({"account_id": accid[order], "value_date": pa.array(vdate[order]), "market_value": mv[order],
                    "net_flow": flow[order], "daily_return": r[order],
                    "reported_value": pa.array(rep[order], mask=np.isnan(rep[order]))})
    bo, yo = bucket[order], year[order]
    cut_at = np.flatnonzero((bo[1:] != bo[:-1]) | (yo[1:] != yo[:-1])) + 1
    for lo, hi in zip(np.append(0, cut_at), np.append(cut_at, n)):
        d = os.path.join(dv, f"bucket={bo[lo]}", f"year={yo[lo]}")
        os.makedirs(d, exist_ok=True)
        pq.write_table(tbl.slice(lo, hi - lo), os.path.join(d, "part-0.parquet"))
    print(f"  {'daily_values':18} {n:>11,} rows in {len(cut_at) + 1} files", flush=True)
    del tbl, ow, bi, r, lg, cs, base_cs, mv, flow, rep, vdate, accid, bucket, year, order

    # ---- positions: (account, security) holdings x 14 calendar days, 5 % duplicated by a second feed
    nh = rng.integers(1, 6, n_acc)
    hold_acc = np.repeat(acc, nh)
    hold_sec = sec[rng.integers(0, n_sec, len(hold_acc))]
    hk = np.unique(np.stack([hold_acc, hold_sec], 1), axis=0)
    days = np.arange(np.datetime64("2026-06-17"), AS_OF + 1)
    nhk = len(hk)
    pa_ = np.repeat(hk[:, 0], len(days))
    ps_ = np.repeat(hk[:, 1], len(days))
    pd_ = np.tile(days, nhk)
    base = np.round(np.repeat(rng.gamma(2.0, 200.0, nhk), len(days)) * (1 + rng.normal(0, 0.01, len(pa_))), 4)
    ovr = np.where(rng.random(len(pa_)) < 0.05, np.round(base * 1.01, 4), np.nan)
    feed = np.ones(len(pa_), dtype=np.int64)
    dup = rng.random(len(pa_)) < 0.05
    pa_ = np.concatenate([pa_, pa_[dup]])
    ps_ = np.concatenate([ps_, ps_[dup]])
    pd_ = np.concatenate([pd_, pd_[dup]])
    ovr = np.concatenate([ovr, np.where(rng.random(dup.sum()) < 0.5, np.nan, np.round(base[dup] * 0.99, 4))])
    base = np.concatenate([base, np.round(base[dup] * 1.02, 4)])
    feed = np.concatenate([feed, np.full(dup.sum(), 2)])
    o = np.lexsort((feed, pd_, ps_, pa_))
    write(out, "positions", {"account_id": pa_[o], "security_id": ps_[o], "pos_date": pa.array(pd_[o]),
                             "feed_id": feed[o], "base_qty": base[o],
                             "override_qty": pa.array(ovr[o], mask=np.isnan(ovr[o]))}, files=8)
    del pa_, ps_, pd_, base, ovr, feed, o

    # ---- prices
    pb = bdays[(bdays >= np.datetime64("2025-07-01")) & (bdays <= AS_OF)]
    no_price = rng.random(n_sec) < 0.01
    late = np.where(rng.random(n_sec) < 0.02, rng.integers(0, len(pb), n_sec), 0)
    s_idx = np.repeat(np.arange(n_sec), len(pb))
    d_idx = np.tile(np.arange(len(pb)), n_sec)
    keep = ~no_price[s_idx] & (d_idx >= late[s_idx]) & (rng.random(len(s_idx)) >= 0.03)
    s_idx, d_idx = s_idx[keep], d_idx[keep]
    px = np.round(rng.lognormal(3.5, 1.0, n_sec)[s_idx] * np.exp(rng.normal(0, 0.02, len(s_idx))), 4)
    write(out, "prices", {"security_id": sec[s_idx], "price_date": pa.array(pb[d_idx]), "close_price": px}, files=4)
    del s_idx, d_idx, px, keep

    # ---- transactions with load_date versions and tombstones
    n_tx = int(1_600_000 * a.scale)
    t_acc_i = rng.integers(0, n_acc, n_tx)
    lo = open_idx[t_acc_i]
    t_bd = bdays[lo + (rng.random(n_tx) * (end_idx - lo)).astype(np.int64)]
    nv = rng.choice([1, 2, 3], n_tx, p=[0.6, 0.3, 0.1])
    tid = np.repeat(np.arange(1, n_tx + 1, dtype=np.int64) * 3 + 11, nv)
    vi = np.arange(nv.sum()) - np.repeat(np.cumsum(nv) - nv, nv)
    t_acc = acc[np.repeat(t_acc_i, nv)]
    t_date = np.repeat(t_bd, nv)
    load = t_date + (1 + vi * 2 + rng.integers(0, 2, len(tid))).astype("timedelta64[D]")
    is_last = np.append(tid[1:] != tid[:-1], True)
    deleted = is_last & (rng.random(len(tid)) < 0.05)
    types = np.array(["BUY", "SELL", "DIV", "FEE", "DEP", "WD"])
    ttype = types[np.repeat(rng.integers(0, 6, n_tx), nv)]
    sign = np.where(np.isin(ttype, ["SELL", "DIV", "DEP"]), 1.0, -1.0)
    amount = np.round(sign * rng.gamma(1.5, 2000.0, len(tid)), 2)
    qty = np.round(np.where(np.isin(ttype, ["BUY", "SELL"]), -sign * rng.gamma(1.5, 20.0, len(tid)), 0.0), 4)
    o = rng.permutation(len(tid))
    write(out, "transactions", {"txn_id": tid[o], "account_id": t_acc[o],
                                "security_id": sec[rng.integers(0, n_sec, len(tid))][o],
                                "trade_date": pa.array(t_date[o]), "load_date": pa.array(load[o]),
                                "txn_type": ttype[o], "amount": amount[o], "quantity": qty[o],
                                "is_deleted": deleted[o]}, files=4)

    # ---- three overlapping sources keyed by (account, security, as_of_date)
    n_key = int(1_000_000 * a.scale)
    kd = bdays[-5:]
    ka = acc[rng.integers(0, n_acc, n_key * 2)]
    ks = sec[rng.integers(0, n_sec, n_key * 2)]
    kdd = kd[rng.integers(0, 5, n_key * 2)]
    kk = np.unique(np.stack([ka, ks, kdd.astype(np.int64)], 1), axis=0)
    kk = kk[rng.permutation(len(kk))[:n_key]]
    for name, frac in (("src_custodian", 0.8), ("src_ledger", 0.6), ("src_manual", 0.1)):
        m = rng.random(len(kk)) < frac
        q = np.round(rng.gamma(2.0, 200.0, m.sum()), 4)
        write(out, name, {"account_id": kk[m, 0], "security_id": kk[m, 1],
                          "as_of_date": pa.array(kk[m, 2].astype("datetime64[D]")), "quantity": q,
                          "market_value": np.round(q * rng.lognormal(3.5, 1.0, m.sum()), 2)})
    print("done", flush=True)


if __name__ == "__main__":
    main()
