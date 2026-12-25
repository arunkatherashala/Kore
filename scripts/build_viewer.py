"""Assemble docs/viewer.html = template + docs/kore-header.js (inlined). Usage: python -I scripts/build_viewer.py"""
from pathlib import Path
ROOT = Path(__file__).resolve().parent.parent
D = ROOT / 'docs'
parts = (D / 'viewer.head.html', D / 'kore-header.js', D / 'viewer.tail.html')
html = ''.join(p.read_text(encoding='utf-8') for p in parts)
(D / 'viewer.html').write_text(html, encoding='utf-8', newline='\n')
print('viewer.html', len(html), 'bytes')
