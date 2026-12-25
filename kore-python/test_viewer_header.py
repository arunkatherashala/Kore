"""Viewer header parser (T7, T8 of docs/reviews/PR_HKORE_VIEWER.md): the Python re-implementation of
docs/kore-header.js equals the pinned golden on every fixture, agrees with the real readers, and the
page inlines the module verbatim without network or innerHTML use."""
import json
import re
import sys
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO / "scripts"))
sys.path.insert(0, str(REPO / "kore-python"))
import viewer_header_py as vh  # noqa: E402
import kore_fileformat as kf  # noqa: E402

GOLDEN = json.loads((REPO / "tests" / "fixtures" / "viewer_golden.json").read_text(encoding="utf-8"))
FIXTURES = vh.fixtures()


def test_golden_covers_every_fixture():
    assert sorted(GOLDEN) == [rel for rel, _ in FIXTURES]
    assert len(GOLDEN) >= 38


@pytest.mark.parametrize("rel,path", FIXTURES, ids=[r for r, _ in FIXTURES])
def test_parse_equals_golden(rel, path):
    d = path.read_bytes()
    got = vh.parse(d[:8 * 1048576], len(d))
    assert json.loads(json.dumps(got)) == GOLDEN[rel]


def test_envelope_fixtures_agree_with_real_readers():
    checked = 0
    for rel, path in FIXTURES:
        g = GOLDEN[rel]
        if not g["ok"] or "refusals" in rel or rel.endswith("small_zstd.hkore") and not _zstd():
            continue
        try:
            if rel.endswith(".hkore"):
                blk = kf.read_hybrid(path)
            else:
                blk = kf.read_file(str(path))
        except Exception:
            continue  # readers refuse some pre-canonical/unknown-layout files: nothing to compare
        assert g["rows"] == blk.num_rows, rel
        assert [c[0] for c in g["schema"]] == [c.name for c in blk.columns], rel
        checked += 1
    assert checked >= 15


def _zstd():
    try:
        import zstandard  # noqa: F401
        return True
    except ImportError:
        return False


def test_refusal_fixtures_are_shown_as_errors_or_flagged():
    assert GOLDEN["tests/fixtures/canonical/refusals/bad_offset_line.kore"]["ok"] is False
    # payload damage is invisible to a header-only viewer (it says so on the page): header still shown
    assert GOLDEN["tests/fixtures/canonical/refusals/truncated.kore"]["ok"] is True
    assert GOLDEN["conformance/default.kore"]["kind"] == "raw-container"
    assert GOLDEN["tests/fixtures/canonical/raw_kore3.kore"]["kind"] == "raw-kore3"


def test_preview_nulls_and_escapes():
    g = GOLDEN["tests/fixtures/canonical/preview_escape.kore"]
    assert g["layout"] == "kore-3" and g["previewExact"] is True
    assert g["schema"][2] == ["new\nline", "BOOL"]
    assert any(cell[1] is None for row in g["preview"] for cell in row)  # \N rendered as null


def test_hkore_compressed_header_visible():
    g = GOLDEN["tests/fixtures/hkore/small_zlib.hkore"]
    assert (g["payloadMagic"], g["payloadCodec"], g["payloadLine"], g["rows"]) == ("K2RZ", "zlib", "K2RZ zlib", 200)
    assert g["schema"] == [["id", "I64"], ["score", "F64"], ["label", "STR"]]


def test_unescape_rejects_bad_sequences():
    for bad in ("\\q", "\\x4", "\\ud800", "\\U00110000"):
        with pytest.raises(ValueError):
            vh.unescape_text(bad)
    assert vh.unescape_text("a\\x20b\\\\c\\U0001f600") == "a b\\c\U0001f600"


def test_viewer_inlines_module_and_is_offline_and_safe():
    html = (REPO / "docs" / "viewer.html").read_text(encoding="utf-8")
    js = (REPO / "docs" / "kore-header.js").read_text(encoding="utf-8")
    assert js in html, "docs/viewer.html is stale: run scripts/build_viewer.py"
    for banned in ("innerHTML", "outerHTML", "document.write", "eval(", "fetch(", "XMLHttpRequest",
                   "WebSocket", "sendBeacon", "http://", "https://", "<link", "src="):
        assert banned not in html, banned
    assert "default-src 'none'" in html
    assert "WASM" in html and "does not decode" in html


def test_viewer_does_not_fake_decode():
    html = (REPO / "docs" / "viewer.html").read_text(encoding="utf-8")
    assert not re.search(r"getFloat64|getBigInt64|DecompressionStream|pako|inflate", html)
