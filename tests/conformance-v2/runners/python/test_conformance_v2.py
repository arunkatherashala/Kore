"""Conformance v2, Python reader. Reads ../../manifest.tsv; each row runs in its own subprocess.

Run: python -I -m pytest -s tests/conformance-v2/runners/python   (set KORE_FFI_LIB to a built kore-ffi)
Prints one "RESULT<TAB>python<TAB>fixture<TAB>outcome<TAB>verdict" line per row.
"""
import subprocess, sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent            # tests/conformance-v2
REPO = ROOT.parent.parent
READER = 'python'


def _tsv(path):
    lines = path.read_text(encoding='utf-8').replace('\r\n', '\n').strip('\n').split('\n')
    head = lines[0].split('\t')
    return [dict(zip(head, ln.split('\t'))) for ln in lines[1:]]


ROWS = _tsv(ROOT / 'manifest.tsv')
DIGESTS = {r['id']: r['digest'] for r in _tsv(ROOT / 'digests.tsv')}


def attempt(row):
    p = subprocess.run([sys.executable, '-I', str(HERE / 'attempt.py'), str(REPO), str(ROOT / row['fixture'].split('#')[0]) + ('#' + row['fixture'].split('#')[1] if '#' in row['fixture'] else ''), row['param']],
                       capture_output=True, text=True, timeout=120)
    lines = [l for l in p.stdout.splitlines() if l.startswith(('ok\t', 'refuse\t'))]
    if p.returncode != 0 or not lines:
        return 'crash'
    kind, _, rest = lines[-1].partition('\t')
    if kind == 'refuse':
        return 'refuse'
    if row['kind'] == 'refuse':
        return 'accepted'
    return 'ok' if rest == DIGESTS[row['digest']] else 'wrongdata'


def verdict(row, outcome):
    ideal = row[READER]
    known = READER in row['known_fail'].split(',')
    if ideal == 'na':
        return 'PASS'
    met = outcome in ('ok', 'refuse') if ideal == 'either' else outcome == ideal
    if met:
        return 'XPASS' if known else 'PASS'
    return 'KNOWN-FAIL' if known else 'FAIL'


@pytest.mark.parametrize('row', ROWS, ids=[r['fixture'] for r in ROWS])
def test_row(row):
    outcome = attempt(row)
    v = verdict(row, outcome)
    print(f"RESULT\t{READER}\t{row['fixture']}\t{outcome}\t{v}")
    assert v in ('PASS', 'KNOWN-FAIL'), f"{row['fixture']}: ideal {row[READER]}, observed {outcome}, {v}"
