"""D1 preparation of the NOAA GHCN-Daily station CSV (mechanical only, docs/live_design.md "D1").
usage: python -I noaa_prepare.py <raw csv> <out dir for the files to feed> <frozen held-out dir> [rows per file, 3000]
Drops the *_ATTRIBUTES columns and the 5 station columns, keeps the row order, writes files of 3000 rows; the last
20% of the rows go to the held-out dir. Refuses to write into a dir that is not empty."""
import csv
import os
import sys

DROP = {"STATION", "LATITUDE", "LONGITUDE", "ELEVATION", "NAME"}
ROWS = 3000


def write(path, head, rows):
    with open(path, "w", newline="") as f:
        w = csv.writer(f, lineterminator="\n")
        w.writerow(head)
        w.writerows(rows)


def main():
    raw, out, held = sys.argv[1:4]
    rows_per = int(sys.argv[4]) if len(sys.argv) > 4 else ROWS
    for d in (out, held):
        os.makedirs(d, exist_ok=True)
        if os.listdir(d):
            raise SystemExit(f"{d} is not empty")
    r = csv.reader(open(raw, newline=""))
    h = next(r)
    keep = [i for i, c in enumerate(h) if not c.endswith("_ATTRIBUTES") and c not in DROP]
    head = [h[i] for i in keep]
    rows = [[row[i] for i in keep] for row in r]
    cut = len(rows) - len(rows) // 5
    feed, hold = rows[:cut], rows[cut:]
    for k in range(0, len(feed), rows_per):
        write(os.path.join(out, f"noaa_{k // rows_per + 1:03d}.csv"), head, feed[k:k + rows_per])
    for k in range(0, len(hold), rows_per):
        write(os.path.join(held, f"noaa_h{k // rows_per + 1:03d}.csv"), head, hold[k:k + rows_per])
    print(f"columns {len(head)}; feed rows {len(feed)} in {(len(feed) + rows_per - 1) // rows_per} files "
          f"({feed[0][head.index('DATE')]}..{feed[-1][head.index('DATE')]}); held-out rows {len(hold)} "
          f"({hold[0][head.index('DATE')]}..{hold[-1][head.index('DATE')]})")


main()
