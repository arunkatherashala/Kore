/* KORE envelope header parser: pure JS, no DOM, no network, no dependencies.
 * Parses ONLY the text header of a KORE canonical envelope file (docs/spec/KORE-FORMAT.md sections 2, 3, 8.4).
 * It never decodes the binary payload and never verifies the header against it (spec 3.6 is for full readers).
 * Used by docs/viewer.html (inlined between the BEGIN/END markers; a test keeps both identical) and by
 * docs/kore-header.test.js (node).
 *
 * parseKoreHeader(Uint8Array head, fileSize?) -> {
 *   ok, kind: 'envelope'|'raw-kore3'|'unknown', error, warnings[], payloadOffset, fileSize,
 *   layout, created, rows, columns, escapeVersion, payloadMagic, payloadCodec, payloadLine,
 *   schema: [{name, type}], previewDeclared, preview: [[{name, value|null}]], previewExact
 * }
 * Strings are returned raw; the caller MUST escape them for HTML (textContent) before display. */
/* BEGIN kore-header */
(function (root) {
  'use strict';
  var ENC = [0x4b, 0x4f, 0x52, 0x45, 0x32, 0x20, 0x6f, 0x66, 0x66, 0x73, 0x65, 0x74, 0x3d]; // "KORE2 offset="
  var MARKERS = [ // marker bytes that end the header text, longest first
    { name: 'raw-v2', bytes: [0, 0x4b, 0x4f, 0x52, 0x45, 0x5f, 0x52, 0x41, 0x57, 0x5f, 0x56, 0x32, 0] },
    { name: 'v3', bytes: [0, 0x4b, 0x4f, 0x52, 0x45, 0x5f, 0x56, 0x33, 0] }
  ];
  var CODECS = { 1: 'zlib', 2: 'zstd' };

  function startsWith(b, pre, at) {
    at = at || 0;
    if (b.length < at + pre.length) return false;
    for (var i = 0; i < pre.length; i++) if (b[at + i] !== pre[i]) return false;
    return true;
  }

  function unescapeText(t) {
    // spec 3.4: \\ , \xHH , \uHHHH , \UHHHHHHHH ; anything else after a backslash is an error
    var out = '', i = 0;
    while (i < t.length) {
      var c = t.charAt(i);
      if (c !== '\\') { out += c; i++; continue; }
      var k = t.charAt(i + 1), n = 0, cp;
      if (k === '\\') { out += '\\'; i += 2; continue; }
      if (k === 'x') n = 2; else if (k === 'u') n = 4; else if (k === 'U') n = 8;
      else throw new Error('bad escape sequence in header text');
      var hex = t.substr(i + 2, n);
      if (hex.length !== n || !/^[0-9a-fA-F]+$/.test(hex)) throw new Error('bad escape sequence in header text');
      cp = parseInt(hex, 16);
      if ((cp >= 0xd800 && cp <= 0xdfff) || cp > 0x10ffff) throw new Error('escape is not a Unicode scalar value');
      out += String.fromCodePoint(cp);
      i += 2 + n;
    }
    return out;
  }

  function parseKoreHeader(bytes, fileSize) {
    if (fileSize === undefined) fileSize = bytes.length; // bytes may be only the head of the file
    var r = {
      ok: false, kind: 'unknown', error: null, warnings: [], payloadOffset: null, fileSize: fileSize,
      layout: null, created: null, rows: null, columns: null, escapeVersion: null, payloadMagic: null,
      payloadCodec: null, payloadLine: null, schema: [], previewDeclared: null, preview: [], previewExact: true
    };
    if (startsWith(bytes, [0x4b, 0x4f, 0x52, 0x45, 3, 0])) { // "KORE" + u16 3 (LE)
      r.kind = 'raw-kore3';
      r.error = 'raw kore-3 payload without envelope: it has no text header, nothing to show without the WASM reader';
      return r;
    }
    if (!startsWith(bytes, ENC) && startsWith(bytes, [0x4b, 0x4f, 0x52, 0x45])) {
      r.kind = 'raw-container';
      r.error = 'raw KORE container without an envelope: it has no text header, nothing to show without the WASM reader';
      return r;
    }
    if (!startsWith(bytes, ENC)) { r.error = 'not a KORE envelope file (does not start with "KORE2 offset=")'; return r; }
    r.kind = 'envelope';
    if (bytes.length < 33 || bytes[23] !== 0x0a) { r.error = 'malformed envelope: bad offset line'; return r; }
    var digits = '';
    for (var d = 13; d < 23; d++) {
      if (bytes[d] < 0x30 || bytes[d] > 0x39) { r.error = 'malformed envelope: offset is not 10 decimal digits'; return r; }
      digits += String.fromCharCode(bytes[d]);
    }
    var P = parseInt(digits, 10);
    if (P < 33 || P > fileSize) { r.error = 'malformed envelope: payload offset outside the file (truncated or corrupt)'; return r; }
    r.payloadOffset = P;
    if (P > bytes.length) { r.error = 'header is larger than the part of the file that was read (' + bytes.length + ' bytes)'; return r; }
    var markerLen = 0;
    for (var m = 0; m < MARKERS.length; m++) {
      var mb = MARKERS[m].bytes;
      if (P - mb.length >= 24 && startsWith(bytes, mb, P - mb.length)) { markerLen = mb.length; break; }
    }
    if (!markerLen) { r.error = 'malformed envelope: payload marker missing (truncated or corrupt)'; return r; }
    var text;
    try {
      text = new TextDecoder('utf-8', { fatal: true }).decode(bytes.subarray(24, P - markerLen));
    } catch (e) { r.error = 'header text is not valid UTF-8'; return r; }
    if (P + 4 <= bytes.length) {
      r.payloadMagic = String.fromCharCode(bytes[P], bytes[P + 1], bytes[P + 2], bytes[P + 3]);
      if (r.payloadMagic === 'K2RZ' && P + 5 <= bytes.length) r.payloadCodec = CODECS[bytes[P + 4]] || ('unknown(' + bytes[P + 4] + ')');
    }
    var lines = text.split('\n');
    var escapeOn = false, i, line, mm, layouts = 0, rowsSeen = 0;
    // first pass: scalar lines and escape version
    for (i = 0; i < lines.length; i++) {
      line = lines[i];
      if (line.indexOf('# Layout: ') === 0) { layouts++; r.layout = line.substring(10); }
      else if (line.indexOf('# Created: ') === 0) r.created = line.substring(11);
      else if (line.indexOf('# HeaderEscape: ') === 0) {
        r.escapeVersion = line.substring(16).trim();
        escapeOn = r.escapeVersion === '1';
      } else if (line.indexOf('# Payload: ') === 0) r.payloadLine = line.substring(11);
      else if ((mm = /^# Rows:\s*([\d,]+)\s+Columns:\s*([\d,]+)\s*$/.exec(line))) {
        rowsSeen++;
        r.rows = parseInt(mm[1].replace(/,/g, ''), 10);
        r.columns = parseInt(mm[2].replace(/,/g, ''), 10);
      }
    }
    if (layouts > 1) { r.error = 'refused: more than one "# Layout:" line'; return r; }
    if (rowsSeen > 1) r.warnings.push('more than one "# Rows:" line');
    if (r.escapeVersion !== null && !escapeOn) r.warnings.push('unknown HeaderEscape version ' + r.escapeVersion + ': names shown as written');
    if (r.escapeVersion === null) r.warnings.push('no "# HeaderEscape:" line: names shown as written');
    function un(s) {
      if (!escapeOn) return s;
      try { return unescapeText(s); } catch (e) { r.warnings.push(e.message + ': shown as written'); return s; }
    }
    // second pass: schema and preview blocks
    var mode = null;
    for (i = 0; i < lines.length; i++) {
      line = lines[i];
      if (line === '# Schema:') { mode = 'schema'; continue; }
      if ((mm = /^# Preview \(first (\d+) rows?\):$/.exec(line))) { mode = 'preview'; r.previewDeclared = parseInt(mm[1], 10); continue; }
      if (line.charAt(0) === '#' && line.indexOf('#   ') !== 0) { mode = null; continue; }
      if (line.indexOf('#   ') !== 0) { if (line !== '') mode = null; continue; }
      var body = line.substring(4);
      if (mode === 'schema') {
        mm = /^(\S+)\s+(\S+)\s*$/.exec(body);
        if (mm) r.schema.push({ name: un(mm[1]), type: mm[2] });
        else r.warnings.push('unparsable schema line');
      } else if (mode === 'preview') {
        if (body.charAt(0) !== '[' || body.charAt(body.length - 1) !== ']') { r.warnings.push('unparsable preview line'); continue; }
        var parts = body.substring(1, body.length - 1).split(' | '), row = [];
        for (var p = 0; p < parts.length; p++) {
          var eq = parts[p].indexOf('=');
          if (eq < 0) { row.push({ name: un(parts[p]), value: null }); continue; }
          var v = parts[p].substring(eq + 1);
          row.push({ name: un(parts[p].substring(0, eq)), value: v === '\\N' ? null : un(v) });
        }
        r.preview.push(row);
      }
    }
    if (r.layout === null) r.previewExact = false; // pre-canonical / .hkore: values are not escaped, split is best effort
    r.ok = true;
    return r;
  }

  var api = { parseKoreHeader: parseKoreHeader, unescapeText: unescapeText };
  if (typeof module !== 'undefined' && module.exports) module.exports = api; else root.KoreHeader = api;
})(typeof self !== 'undefined' ? self : this);
/* END kore-header */
