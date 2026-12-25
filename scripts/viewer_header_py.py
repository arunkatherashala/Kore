"""Independent Python re-implementation of docs/kore-header.js (golden for the viewer parser).
Usage: python -I scripts/viewer_header_py.py   -> rewrites tests/fixtures/viewer_golden.json (only when the
parser contract changes on purpose). The node test docs/kore-header.test.js compares the JS output with it."""
import json, re, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MARKERS = [b'\x00KORE_RAW_V2\x00', b'\x00KORE_V3\x00']
CODECS = {1: 'zlib', 2: 'zstd'}


def unescape_text(t):
    out, i = [], 0
    while i < len(t):
        c = t[i]
        if c != '\\':
            out.append(c); i += 1; continue
        k = t[i + 1:i + 2]
        if k == '\\':
            out.append('\\'); i += 2; continue
        n = {'x': 2, 'u': 4, 'U': 8}.get(k)
        if n is None:
            raise ValueError('bad escape sequence in header text')
        hx = t[i + 2:i + 2 + n]
        if len(hx) != n or not re.fullmatch(r'[0-9a-fA-F]+', hx):
            raise ValueError('bad escape sequence in header text')
        cp = int(hx, 16)
        if 0xD800 <= cp <= 0xDFFF or cp > 0x10FFFF:
            raise ValueError('escape is not a Unicode scalar value')
        out.append(chr(cp)); i += 2 + n
    return ''.join(out)


def parse(b, file_size=None):
    if file_size is None:
        file_size = len(b)
    r = dict(ok=False, kind='unknown', error=None, warnings=[], payloadOffset=None, fileSize=file_size,
             layout=None, created=None, rows=None, columns=None, escapeVersion=None, payloadMagic=None,
             payloadCodec=None, payloadLine=None, schema=[], previewDeclared=None, preview=[], previewExact=True)
    if b[:6] == b'KORE\x03\x00':
        r['kind'] = 'raw-kore3'
        r['error'] = 'raw kore-3 payload without envelope: it has no text header, nothing to show without the WASM reader'
        return r
    if b[:4] == b'KORE' and not b.startswith(b'KORE2 offset='):
        r['kind'] = 'raw-container'
        r['error'] = 'raw KORE container without an envelope: it has no text header, nothing to show without the WASM reader'
        return r
    if not b.startswith(b'KORE2 offset='):
        r['error'] = 'not a KORE envelope file (does not start with "KORE2 offset=")'; return r
    r['kind'] = 'envelope'
    if len(b) < 33 or b[23] != 0x0A:
        r['error'] = 'malformed envelope: bad offset line'; return r
    dg = b[13:23]
    if not all(0x30 <= x <= 0x39 for x in dg):
        r['error'] = 'malformed envelope: offset is not 10 decimal digits'; return r
    P = int(dg)
    if P < 33 or P > file_size:
        r['error'] = 'malformed envelope: payload offset outside the file (truncated or corrupt)'; return r
    r['payloadOffset'] = P
    if P > len(b):
        r['error'] = f'header is larger than the part of the file that was read ({len(b)} bytes)'; return r
    mlen = 0
    for m in MARKERS:
        if P - len(m) >= 24 and b[P - len(m):P] == m:
            mlen = len(m); break
    if not mlen:
        r['error'] = 'malformed envelope: payload marker missing (truncated or corrupt)'; return r
    try:
        text = b[24:P - mlen].decode('utf-8')
    except UnicodeDecodeError:
        r['error'] = 'header text is not valid UTF-8'; return r
    if P + 4 <= len(b):
        r['payloadMagic'] = ''.join(chr(x) for x in b[P:P + 4])
        if r['payloadMagic'] == 'K2RZ' and P + 5 <= len(b):
            r['payloadCodec'] = CODECS.get(b[P + 4], f'unknown({b[P + 4]})')
    lines = text.split('\n')
    esc_on, layouts, rows_seen = False, 0, 0
    for line in lines:
        if line.startswith('# Layout: '):
            layouts += 1; r['layout'] = line[10:]
        elif line.startswith('# Created: '):
            r['created'] = line[11:]
        elif line.startswith('# HeaderEscape: '):
            r['escapeVersion'] = line[16:].strip(); esc_on = r['escapeVersion'] == '1'
        elif line.startswith('# Payload: '):
            r['payloadLine'] = line[11:]
        else:
            mm = re.fullmatch(r'# Rows:\s*([\d,]+)\s+Columns:\s*([\d,]+)\s*', line)
            if mm:
                rows_seen += 1
                r['rows'] = int(mm.group(1).replace(',', '')); r['columns'] = int(mm.group(2).replace(',', ''))
    if layouts > 1:
        r['error'] = 'refused: more than one "# Layout:" line'; return r
    if rows_seen > 1:
        r['warnings'].append('more than one "# Rows:" line')
    if r['escapeVersion'] is not None and not esc_on:
        r['warnings'].append(f"unknown HeaderEscape version {r['escapeVersion']}: names shown as written")
    if r['escapeVersion'] is None:
        r['warnings'].append('no "# HeaderEscape:" line: names shown as written')

    def un(s):
        if not esc_on:
            return s
        try:
            return unescape_text(s)
        except ValueError as e:
            r['warnings'].append(f'{e}: shown as written'); return s
    mode = None
    for line in lines:
        if line == '# Schema:':
            mode = 'schema'; continue
        mm = re.fullmatch(r'# Preview \(first (\d+) rows?\):', line)
        if mm:
            mode = 'preview'; r['previewDeclared'] = int(mm.group(1)); continue
        if line[:1] == '#' and not line.startswith('#   '):
            mode = None; continue
        if not line.startswith('#   '):
            if line != '':
                mode = None
            continue
        body = line[4:]
        if mode == 'schema':
            mm = re.fullmatch(r'(\S+)\s+(\S+)\s*', body)
            if mm:
                r['schema'].append([un(mm.group(1)), mm.group(2)])
            else:
                r['warnings'].append('unparsable schema line')
        elif mode == 'preview':
            if body[:1] != '[' or body[-1:] != ']':
                r['warnings'].append('unparsable preview line'); continue
            row = []
            for part in body[1:-1].split(' | '):
                eq = part.find('=')
                if eq < 0:
                    row.append([un(part), None]); continue
                v = part[eq + 1:]
                row.append([un(part[:eq]), None if v == '\\N' else un(v)])
            r['preview'].append(row)
    if r['layout'] is None:
        r['previewExact'] = False
    r['ok'] = True
    return r


def fixtures():
    out = []
    for base in ('tests/fixtures', 'conformance', 'kore-python/fixtures'):
        for ext in ('*.kore', '*.hkore'):
            out += sorted((ROOT / base).rglob(ext))
    return sorted({p.relative_to(ROOT).as_posix(): p for p in out}.items())


def golden():
    g = {}
    for rel, p in fixtures():
        d = p.read_bytes()
        g[rel] = parse(d[:8 * 1048576], len(d))
    return g


if __name__ == '__main__':
    g = golden()
    (ROOT / 'tests' / 'fixtures' / 'viewer_golden.json').write_text(
        json.dumps(g, indent=1, sort_keys=True, ensure_ascii=True) + '\n', encoding='utf-8', newline='\n')
    print(len(g), 'fixtures;', sum(1 for v in g.values() if v['ok']), 'parsed ok')
