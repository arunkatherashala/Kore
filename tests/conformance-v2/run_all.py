"""Runs every conformance v2 runner and prints a reader x fixture matrix. Exit 0 only if all pass.

  KORE_FFI_LIB=<built kore_ffi lib> CARGO_TARGET_DIR=<dir> python -I tests/conformance-v2/run_all.py [--skip java]

Cell: PASS, KNOWN-FAIL (violates the ideal, listed in manifest known_fail), FAIL, XPASS (a known-fail
now behaves correctly: update the manifest), NOT-RUN, or n/a (reader has no such entry point). The text after the slash is the observed outcome.
"""
import os, shutil, subprocess, sys
from pathlib import Path

root = Path(__file__).resolve().parent
repo = root.parent.parent
skip = set(sys.argv[sys.argv.index('--skip') + 1:]) if '--skip' in sys.argv else set()
exe = sys.executable
runs = {
    'rust': [shutil.which('cargo') or 'cargo', 'test', '--manifest-path', str(root / 'runners/rust/Cargo.toml'), '--', '--nocapture'],
    'python': [exe, '-I', '-m', 'pytest', '-s', '-q', '-p', 'no:cacheprovider', str(root / 'runners/python')],
    'java': [exe, '-I', str(root / 'runners/java/run_java.py')],
}
res, status = {}, {}
for name, cmd in runs.items():
    if name in skip:
        status[name] = 'skipped'
        continue
    p = subprocess.run(cmd, capture_output=True, text=True, cwd=str(repo))
    status[name] = p.returncode
    (root / f'last_{name}.log').write_text(p.stdout + p.stderr, encoding='utf-8')
    for ln in p.stdout.splitlines():
        ln = ln.lstrip('.F')
        if ln.startswith('RESULT\t'):
            _, rd, fx, outc, v = ln.split('\t')
            res[(rd, fx)] = (v, outc)
rows = [l.split('\t') for l in (root / 'manifest.tsv').read_text(encoding='utf-8').splitlines()[1:]]
readers = ['rust', 'python', 'java']
print(f"{'fixture':44}" + ''.join(f'{r:24}' for r in readers))
bad = False
for r in rows:
    fx = r[0]
    cells = []
    for i, rd in enumerate(readers):
        if r[4 + i] == 'na':
            cells.append('n/a')
            continue
        v, o = res.get((rd, fx), ('NOT-RUN', '-'))
        if v in ('FAIL', 'XPASS'):
            bad = True
        cells.append(f'{v}/{o}')
    print(f"{fx.split('/')[-1]:44}" + ''.join(f'{c:24}' for c in cells))
for k, v in status.items():
    print(f'runner {k}: exit {v}')
    if v not in (0, 'skipped'):
        bad = True
sys.exit(1 if bad else 0)
