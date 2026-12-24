package com.github.arunkatherashala.kore;

import com.github.luben.zstd.Zstd;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.nio.charset.CharacterCodingException;
import java.nio.charset.CodingErrorAction;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.zip.CRC32;

/**
 * Reader of the canonical {@code .kore} file (docs/spec/KORE-FORMAT.md): the {@code KORE2} envelope
 * with {@code # Layout: kore-3} and a kore-store version-3 payload, or a raw kore-3 payload.
 *
 * <p>Columns come back as boxed arrays with {@code null} for NULL rows: {@code Long[]} (I64),
 * {@code Double[]} (F64), {@code Boolean[]} (BOOL), {@code String[]} (STR). Every other layout is
 * refused with a {@link KoreFormatException} naming it (this reader never guesses): pre-canonical
 * layouts ({@code native-1}, {@code python-1}, {@code legacy}), unknown layouts, raw containers of other
 * versions, damaged files (CRC, truncation, trailing bytes) and headers that disagree with the payload.
 */
public final class KoreCanonicalReader {

    /** Thrown for every refusal; the message names the reason. */
    public static final class KoreFormatException extends IllegalArgumentException {
        public KoreFormatException(String message) { super(message); }
    }

    public static final String LAYOUT = "kore-3";
    private static final byte[] MARKER = {0, 'K', 'O', 'R', 'E', '_', 'V', '3', 0};
    private static final byte[] OFFSET_PREFIX = "KORE2 offset=".getBytes(StandardCharsets.US_ASCII);
    private static final int OFFSET_LINE = 24;
    private static final long MAX_ROWS = 1L << 28;
    private static final long MAX_RAW = 1L << 31;
    private static final int MIN_ENTRY = 2 + 1 + 1 + 1 + 8 + 4;

    private KoreCanonicalReader() {}

    private static KoreFormatException bad(String m) { return new KoreFormatException(m); }

    // ── public API ───────────────────────────────────────────────────────────

    public static DataBlock readFile(Path path) throws IOException { return read(Files.readAllBytes(path)); }

    public static DataBlock read(byte[] data) { return read(data, null); }

    /** Read only {@code columns} (in that order); null = all. */
    public static DataBlock read(byte[] data, List<String> columns) {
        try {
            Envelope env = envelope(data);
            byte[] payload;
            if (env == null) {
                if (!isV3(data, 0)) throw bad(describeRaw(data));
                payload = data;
            } else {
                payload = java.util.Arrays.copyOfRange(data, env.offset, data.length);
            }
            Directory dir = directory(payload);
            if (env != null) verifyHeader(env.header, dir);
            return decode(payload, dir, columns);
        } catch (ArrayIndexOutOfBoundsException | NegativeArraySizeException e) {
            throw bad("corrupt .kore data");
        }
    }

    /** Layout name of an envelope file ("kore-3", "native-1", ...), "legacy" for a layout-less envelope,
     *  "raw-vN" for a raw KORE container; refuses malformed envelopes and unknown magics. */
    public static String detectLayout(byte[] data) {
        Envelope env = envelopeAny(data);
        if (env != null) return env.layout == null ? "legacy" : env.layout;
        if (data.length >= 6 && data[0] == 'K' && data[1] == 'O' && data[2] == 'R' && data[3] == 'E')
            return "raw-v" + ((data[4] & 0xFF) | (data[5] & 0xFF) << 8);
        throw bad("not a KORE file (unknown magic)");
    }

    /** The header text of an envelope file (informational; not verified). */
    public static String header(byte[] data) {
        Envelope env = envelopeAny(data);
        if (env == null) throw bad("not a KORE2 envelope file");
        return env.header;
    }

    // ── envelope ─────────────────────────────────────────────────────────────

    private static final class Envelope {
        String layout; String header; int offset;
    }

    private static Envelope envelopeAny(byte[] d) {
        if (d.length < 5 || d[0] != 'K' || d[1] != 'O' || d[2] != 'R' || d[3] != 'E' || d[4] != '2') return null;
        if (d.length < OFFSET_LINE || d[23] != '\n') throw bad("malformed KORE2 envelope: the first line must be 'KORE2 offset=' + 10 digits");
        for (int i = 0; i < 13; i++) if (d[i] != OFFSET_PREFIX[i]) throw bad("malformed KORE2 envelope: the first line must be 'KORE2 offset=' + 10 digits");
        long off = 0;
        for (int i = 13; i < 23; i++) {
            if (d[i] < '0' || d[i] > '9') throw bad("malformed KORE2 envelope: the first line must be 'KORE2 offset=' + 10 digits");
            off = off * 10 + (d[i] - '0');
        }
        if (off < OFFSET_LINE + MARKER.length || off > d.length)
            throw bad("KORE2 envelope offset " + off + " is outside the file (" + d.length + " bytes): truncated or corrupt");
        int o = (int) off;
        for (int i = 0; i < MARKER.length; i++)
            if (d[o - MARKER.length + i] != MARKER[i]) throw bad("KORE2 envelope marker missing at the payload offset: truncated or corrupt");
        String header;
        try {
            header = StandardCharsets.UTF_8.newDecoder().onMalformedInput(CodingErrorAction.REPORT)
                .onUnmappableCharacter(CodingErrorAction.REPORT)
                .decode(ByteBuffer.wrap(d, OFFSET_LINE, o - MARKER.length - OFFSET_LINE)).toString();
        } catch (CharacterCodingException e) {
            throw bad("KORE2 envelope header is not valid UTF-8");
        }
        Envelope env = new Envelope();
        env.header = header;
        env.offset = o;
        for (String line : header.split("\n", -1)) {
            if (line.startsWith("# Layout: ")) {
                if (env.layout != null) throw bad("KORE2 envelope has more than one '# Layout:' line");
                env.layout = line.substring(10);
            }
        }
        return env;
    }

    private static Envelope envelope(byte[] d) {
        Envelope env = envelopeAny(d);
        if (env == null) return null;
        if (env.layout == null)
            throw bad("'legacy' is a Python-only .kore dialect (part of the table lives in the text header); read it with the Python kore-fileformat read_file, or rewrite it as kore-3");
        if (env.layout.equals("python-1"))
            throw bad("'python-1' is a Python-only .kore dialect; read it with the Python kore-fileformat read_file, or rewrite it as kore-3");
        if (!env.layout.equals(LAYOUT))
            throw bad("unsupported .kore layout '" + env.layout + "': this Java reader knows kore-3 (rewrite the file as kore-3, or read it with kore-store (canonical module) / kore-fileformat)");
        if (!isV3(d, env.offset)) throw bad("layout kore-3 but the payload is not a version-3 container");
        return env;
    }

    private static boolean isV3(byte[] d, int at) {
        return d.length >= at + 6 && d[at] == 'K' && d[at + 1] == 'O' && d[at + 2] == 'R' && d[at + 3] == 'E'
            && d[at + 4] == 3 && d[at + 5] == 0;
    }

    private static String describeRaw(byte[] d) {
        if (d.length >= 8 && d[0] == 'K' && d[1] == 'O' && d[2] == 'R' && d[3] == 'E' && d[4] == 2 && d[5] == 0 && d[6] == 0 && d[7] == 0)
            return "not a kore-3 file: this looks like a file of the deprecated standalone crate (a different format under the same magic)";
        if (d.length >= 6 && d[0] == 'K' && d[1] == 'O' && d[2] == 'R' && d[3] == 'E')
            return "not a kore-3 file: raw KORE container version " + ((d[4] & 0xFF) | (d[5] & 0xFF) << 8) + " (pre-canonical; read it with kore-store (canonical module) / kore-fileformat)";
        return "not a KORE file (unknown magic)";
    }

    // ── header verification (spec 3.6) ──────────────────────────────────────

    static String unescape(String s) {
        StringBuilder out = new StringBuilder(s.length());
        int i = 0;
        while (i < s.length()) {
            char c = s.charAt(i);
            if (c != '\\') { out.append(c); i++; continue; }
            if (i + 1 >= s.length()) throw bad("bad escape in kore-3 header");
            char k = s.charAt(i + 1);
            if (k == '\\') { out.append('\\'); i += 2; continue; }
            int w = k == 'x' ? 2 : k == 'u' ? 4 : k == 'U' ? 8 : -1;
            if (w < 0 || i + 2 + w > s.length()) throw bad("bad escape in kore-3 header");
            String hex = s.substring(i + 2, i + 2 + w);
            for (int j = 0; j < hex.length(); j++) if (Character.digit(hex.charAt(j), 16) < 0) throw bad("bad escape in kore-3 header");
            long v = Long.parseLong(hex, 16);
            if (v > 0x10FFFF || (v >= 0xD800 && v <= 0xDFFF)) throw bad("escape is not a Unicode scalar value");
            out.appendCodePoint((int) v);
            i += 2 + w;
        }
        return out.toString();
    }

    private static boolean decimal(String s) {
        if (s.isEmpty() || s.length() > 19 || (s.length() > 1 && s.charAt(0) == '0')) return false;
        for (int i = 0; i < s.length(); i++) if (s.charAt(i) < '0' || s.charAt(i) > '9') return false;
        return true;
    }

    private static void verifyHeader(String text, Directory dir) {
        if (!text.endsWith("\n")) throw bad("kore-3 header must end with a newline");
        if (text.indexOf('\r') >= 0 || text.indexOf('\0') >= 0) throw bad("kore-3 header contains CR or NUL");
        String[] lines = text.substring(0, text.length() - 1).split("\n", -1);
        long rows = -1, cols = -1;
        List<String[]> schema = null;
        boolean escaped = false;
        for (int i = 0; i < lines.length; i++) {
            String l = lines[i];
            if (!l.startsWith("#")) throw bad("kore-3 header line " + (i + 1) + " does not start with '#'");
            if (l.startsWith("# Rows: ")) {
                if (rows >= 0) throw bad("duplicate '# Rows:' line");
                int sep = l.indexOf("  Columns: ");
                if (sep < 0) throw bad("bad '# Rows:' line");
                String r = l.substring(8, sep), c = l.substring(sep + 11);
                if (!decimal(r) || !decimal(c)) throw bad("bad '# Rows:' line");
                rows = Long.parseLong(r);
                cols = Long.parseLong(c);
            } else if (l.equals("# Schema:")) {
                if (schema != null) throw bad("duplicate '# Schema:' line");
                schema = new ArrayList<>();
                while (i + 1 < lines.length && lines[i + 1].startsWith("#   ") && !lines[i + 1].startsWith("#   [")) {
                    i++;
                    String e = lines[i].substring(4);
                    int sp = e.indexOf(' ');
                    if (sp < 0) throw bad("bad schema line");
                    String ty = e.substring(sp + 1);
                    if (!ty.equals("I64") && !ty.equals("F64") && !ty.equals("BOOL") && !ty.equals("STR"))
                        throw bad("unknown dtype '" + ty + "' in header");
                    schema.add(new String[]{unescape(e.substring(0, sp)), ty});
                }
            } else if (l.startsWith("# HeaderEscape: ")) {
                if (!l.equals("# HeaderEscape: 1"))
                    throw bad("unknown header escape version in '" + l + "' (this reader knows 1): file written by a newer or foreign writer");
                if (escaped) throw bad("duplicate '# HeaderEscape:' line");
                escaped = true;
            }
        }
        if (rows < 0) throw bad("kore-3 header has no '# Rows:' line");
        if (schema == null) throw bad("kore-3 header has no '# Schema:' line");
        if (!escaped) throw bad("kore-3 header has no '# HeaderEscape: 1' line");
        if (rows != dir.rows) throw mismatch("row count");
        if (cols != dir.names.size() || schema.size() != dir.names.size()) throw mismatch("column count");
        for (int i = 0; i < schema.size(); i++) {
            String want = typeName(dir.dtypes.get(i));
            if (!schema.get(i)[0].equals(dir.names.get(i)) || !schema.get(i)[1].equals(want))
                throw mismatch("column '" + dir.names.get(i) + "'");
        }
    }

    private static KoreFormatException mismatch(String what) {
        return bad("kore-3 header disagrees with the payload (" + what + "): corrupt or edited file");
    }

    private static String typeName(int dtype) {
        switch (dtype) { case 1: return "I64"; case 2: return "F64"; case 3: return "BOOL"; case 4: case 5: return "STR"; default: return "?"; }
    }

    // ── payload directory (spec 4) ──────────────────────────────────────────

    private static final class Directory {
        long rows;
        final List<String> names = new ArrayList<>();
        final List<Integer> dtypes = new ArrayList<>(), transforms = new ArrayList<>(), stages = new ArrayList<>();
        final List<Long> crcs = new ArrayList<>();
        final List<Integer> starts = new ArrayList<>(), ends = new ArrayList<>();
    }

    private static long u(byte[] p, int at, int n) {
        if (at < 0 || at + n > p.length) throw bad("truncated .kore data");
        long v = 0;
        for (int i = n - 1; i >= 0; i--) v = (v << 8) | (p[at + i] & 0xFF);
        return v;
    }

    private static long crc(byte[] p, int from, int to) {
        CRC32 c = new CRC32();
        c.update(p, from, to - from);
        return c.getValue();
    }

    private static Directory directory(byte[] p) {
        if (!isV3(p, 0)) throw bad("not a version-3 container");
        long ncols = u(p, 6, 4);
        long rows = u(p, 10, 8);
        int pos = 18;
        if (ncols > (p.length - pos) / MIN_ENTRY) throw bad("implausible column count");
        Directory d = new Directory();
        long[] lens = new long[(int) ncols];
        for (int i = 0; i < ncols; i++) {
            int nl = (int) u(p, pos, 2);
            pos += 2;
            if (pos + nl + 15 > p.length) throw bad("truncated .kore data");
            String name;
            try {
                name = StandardCharsets.UTF_8.newDecoder().onMalformedInput(CodingErrorAction.REPORT)
                    .decode(ByteBuffer.wrap(p, pos, nl)).toString();
            } catch (CharacterCodingException e) {
                throw bad("invalid UTF-8 column name");
            }
            pos += nl;
            int dtype = p[pos] & 0xFF;
            if (dtype < 1 || dtype > 7) throw bad("unknown dtype " + dtype);
            d.names.add(name);
            d.dtypes.add(dtype);
            d.transforms.add(p[pos + 1] & 0xFF);
            d.stages.add(p[pos + 2] & 0xFF);
            lens[i] = u(p, pos + 3, 8);
            d.crcs.add(u(p, pos + 11, 4));
            pos += 15;
        }
        long dcrc = u(p, pos, 4);
        if (crc(p, 0, pos) != dcrc) throw bad("checksum mismatch in file header/directory");
        pos += 4;
        if (rows < 0 || rows > MAX_ROWS) throw bad("implausible row count");
        d.rows = rows;
        for (long len : lens) {
            if (len < 0 || len > p.length - pos) throw bad("truncated .kore data");
            d.starts.add(pos);
            pos += (int) len;
            d.ends.add(pos);
        }
        if (pos != p.length) throw bad("trailing bytes after last column");
        return d;
    }

    private static DataBlock decode(byte[] p, Directory d, List<String> columns) {
        List<Integer> keep = new ArrayList<>();
        if (columns == null) {
            for (int i = 0; i < d.names.size(); i++) keep.add(i);
        } else {
            for (String c : new LinkedHashSet<>(columns)) {
                int i = d.names.indexOf(c);
                if (i < 0) throw bad("column not found: " + c);
                keep.add(i);
            }
        }
        int n = (int) d.rows;
        List<ColumnData> out = new ArrayList<>();
        for (int i : keep) {
            String name = d.names.get(i);
            int a = d.starts.get(i), b = d.ends.get(i);
            if (crc(p, a, b) != d.crcs.get(i)) throw bad("checksum mismatch in column '" + name + "'");
            try {
                byte[] raw = unstage(java.util.Arrays.copyOfRange(p, a, b), d.stages.get(i), name);
                out.add(transform(name, raw, d.dtypes.get(i), d.transforms.get(i), n));
            } catch (KoreFormatException e) {
                throw bad("column '" + name + "': " + e.getMessage());
            }
        }
        return new DataBlock(out, n);
    }

    // ── varints, nulls ───────────────────────────────────────────────────────

    private static final class Cursor {
        final byte[] d; int pos;
        Cursor(byte[] d) { this.d = d; }
        int left() { return d.length - pos; }
        int u8() { if (pos >= d.length) throw bad("truncated"); return d[pos++] & 0xFF; }
        long varint() {
            long v = 0; int shift = 0;
            while (true) {
                if (pos >= d.length) throw bad("truncated varint");
                int b = d[pos++] & 0xFF;
                if (shift == 63 && b > 1) throw bad("varint overflow");
                v |= (long) (b & 0x7F) << shift;
                if ((b & 0x80) == 0) return v;
                shift += 7;
                if (shift > 63) throw bad("varint overflow");
            }
        }
        int length() {
            long v = varint();
            if (v < 0 || v > Integer.MAX_VALUE) throw bad("length overflow");
            return (int) v;
        }
    }

    /** null bitmap or null; cursor advanced. */
    private static byte[] nulls(Cursor c, int n) {
        int flag = c.u8();
        if (flag == 0) return null;
        if (flag != 1) throw bad("bad null flag");
        int len = (n + 7) / 8;
        if (c.left() < len) throw bad("truncated null bitmap");
        byte[] bm = java.util.Arrays.copyOfRange(c.d, c.pos, c.pos + len);
        c.pos += len;
        if (n % 8 != 0 && len > 0 && ((bm[len - 1] & 0xFF) >>> (n % 8)) != 0) throw bad("stray bits in null bitmap");
        return bm;
    }

    private static boolean isNull(byte[] bm, int i) { return bm != null && ((bm[i >> 3] >>> (i & 7)) & 1) == 1; }

    private static int nonNull(byte[] bm, int n) {
        if (bm == null) return n;
        int k = 0;
        for (byte b : bm) k += Integer.bitCount(b & 0xFF);
        return n - k;
    }

    private static String utf8(byte[] d, int from, int len) {
        try {
            return StandardCharsets.UTF_8.newDecoder().onMalformedInput(CodingErrorAction.REPORT)
                .decode(ByteBuffer.wrap(d, from, len)).toString();
        } catch (CharacterCodingException e) {
            throw bad("invalid UTF-8 in string column");
        }
    }

    /** Packed blocks (spec 6.3): fills out[from .. from+count) from 4096-value blocks of
     *  min:i64 | width:u8 | ceil(len*width/8) bytes. Refuses width > 64, stray bits and truncation. */
    private static void unpack(Cursor c, long[] out, int from, int count) {
        int done = 0;
        while (done < count) {
            int len = Math.min(count - done, 4096);
            if (c.left() < 9) throw bad("truncated packed block");
            long min = u(c.d, c.pos, 8);
            int w = c.d[c.pos + 8] & 0xFF;
            c.pos += 9;
            if (w > 64) throw bad("bad packed width");
            long bits = (long) len * w;
            long nb = (bits + 7) / 8;
            if (c.left() < nb) throw bad("truncated packed block");
            int base = c.pos;
            int used = (int) (bits % 8);
            if (used != 0 && ((c.d[base + (int) nb - 1] & 0xFF) >>> used) != 0) throw bad("stray bits in packed block");
            for (int i = 0; i < len; i++) {
                long v = 0;
                long bp = (long) i * w;
                int got = 0;
                while (got < w) {
                    int idx = base + (int) (bp >> 3);
                    int off = (int) (bp & 7);
                    int take = Math.min(8 - off, w - got);
                    long b = ((c.d[idx] & 0xFF) >>> off) & ((1 << take) - 1);
                    v |= b << got;
                    got += take;
                    bp += take;
                }
                out[from + done + i] = min + v;
            }
            c.pos += (int) nb;
            done += len;
        }
    }

    // ── transforms (spec 6) ──────────────────────────────────────────────────

    private static ColumnData transform(String name, byte[] d, int dtype, int t, int n) {
        Cursor c = new Cursor(d);
        if (dtype == 1 && t <= 2) {
            byte[] bm = nulls(c, n);
            int nn = nonNull(bm, n);
            if (t == 0 && (long) c.left() != (long) nn * 8) throw bad("i64 payload length mismatch");
            Long[] out = new Long[n];
            long prev = 0;
            for (int i = 0; i < n; i++) {
                if (isNull(bm, i)) continue;
                if (t == 0) { out[i] = u(d, c.pos, 8); c.pos += 8; continue; }
                long v = c.varint();
                long x = (v >>> 1) ^ -(v & 1);
                if (t == 1) { prev += x; x = prev; }
                out[i] = x;
            }
            if (c.left() != 0) throw bad("trailing bytes in column payload");
            return new ColumnData(name, DataType.I64, out, null);
        }
        if (dtype == 1 && (t == 7 || t == 8)) {
            byte[] bm = nulls(c, n);
            int nn = nonNull(bm, n);
            long[] vals = new long[nn];
            if (t == 7) unpack(c, vals, 0, nn);
            else if (nn > 0) {
                vals[0] = u(d, c.pos, 8);
                c.pos += 8;
                unpack(c, vals, 1, nn - 1);
                for (int k = 1; k < nn; k++) vals[k] += vals[k - 1];  // wrapping, like the writer's differences
            }
            if (c.left() != 0) throw bad("trailing bytes in column payload");
            Long[] out = new Long[n];
            int k = 0;
            for (int i = 0; i < n; i++) if (!isNull(bm, i)) out[i] = vals[k++];
            return new ColumnData(name, DataType.I64, out, null);
        }
        if (dtype == 2 && t == 0) {
            byte[] bm = nulls(c, n);
            if ((long) c.left() != (long) nonNull(bm, n) * 8) throw bad("f64 payload length mismatch");
            Double[] out = new Double[n];
            for (int i = 0; i < n; i++) {
                if (isNull(bm, i)) continue;
                out[i] = Double.longBitsToDouble(u(d, c.pos, 8));
                c.pos += 8;
            }
            return new ColumnData(name, DataType.F64, out, null);
        }
        if (dtype == 3 && t == 0) {
            byte[] bm = nulls(c, n);
            if (c.left() != (n + 7) / 8) throw bad("bool payload length mismatch");
            Boolean[] out = new Boolean[n];
            for (int i = 0; i < n; i++)
                if (!isNull(bm, i)) out[i] = ((d[c.pos + (i >> 3)] >>> (i & 7)) & 1) == 1;
            return new ColumnData(name, DataType.BOOL, out, null);
        }
        if (dtype == 5 && t == 0) {
            if (d.length < 2) throw bad("str_dict payload malformed");
            int cnt = (int) u(d, 0, 2), pos = 2;
            List<String> words = new ArrayList<>();
            for (int k = 0; k < cnt && pos + 2 <= d.length; k++) {
                int ln = (int) u(d, pos, 2);
                pos += 2;
                if (pos + ln > d.length) break;
                words.add(new String(d, pos, ln, StandardCharsets.UTF_8));
                pos += ln;
            }
            if (d.length - pos < n) throw bad("str_dict payload malformed");
            String[] out = new String[n];
            for (int i = 0; i < n; i++) {
                int code = d[pos + i] & 0xFF;
                if (code == 255) continue;
                if (code >= words.size()) throw bad("str_dict payload malformed");
                out[i] = words.get(code);
            }
            return new ColumnData(name, DataType.STR, out, null);
        }
        if (dtype == 4 && t == 0) {
            byte[] bm = nulls(c, n);
            int nn = nonNull(bm, n);
            int[] lens = new int[nn];
            long total = 0;
            for (int k = 0; k < nn; k++) { lens[k] = c.length(); total += lens[k]; }
            if (c.left() != total) throw bad("string bytes length mismatch");
            String[] out = new String[n];
            int k = 0;
            for (int i = 0; i < n; i++) {
                if (isNull(bm, i)) continue;
                out[i] = utf8(d, c.pos, lens[k]);
                c.pos += lens[k++];
            }
            return new ColumnData(name, DataType.STR, out, null);
        }
        if (dtype == 4 && t == 9) {
            int cnt = c.length();
            if (cnt > d.length) throw bad("implausible dictionary size");
            int[] lens = new int[cnt];
            long total = 0;
            for (int k = 0; k < cnt; k++) { lens[k] = c.length(); total += lens[k]; }
            if (total > c.left()) throw bad("truncated dictionary");
            String[] words = new String[cnt];
            for (int k = 0; k < cnt; k++) { words[k] = utf8(d, c.pos, lens[k]); c.pos += lens[k]; }
            long[] codes = new long[n];
            unpack(c, codes, 0, n);
            if (c.left() != 0) throw bad("trailing bytes in column payload");
            String[] out = new String[n];
            for (int i = 0; i < n; i++) {
                if (codes[i] == 0) continue;
                if (codes[i] < 0 || codes[i] > cnt) throw bad("dictionary code out of range");
                out[i] = words[(int) codes[i] - 1];
            }
            return new ColumnData(name, DataType.STR, out, null);
        }
        if (dtype == 4 && t == 3) {
            int cnt = c.length();
            if (cnt > d.length) throw bad("implausible dictionary size");
            int[] lens = new int[cnt];
            long total = 0;
            for (int k = 0; k < cnt; k++) { lens[k] = c.length(); total += lens[k]; }
            if (total > c.left()) throw bad("truncated dictionary");
            String[] words = new String[cnt];
            for (int k = 0; k < cnt; k++) { words[k] = utf8(d, c.pos, lens[k]); c.pos += lens[k]; }
            int width = c.u8();
            if (width != 1 && width != 2 && width != 4) throw bad("bad code width");
            if ((long) c.left() != (long) n * width) throw bad("dictionary codes length mismatch");
            String[] out = new String[n];
            for (int i = 0; i < n; i++) {
                long code = u(d, c.pos + i * width, width);
                if (code == 0) continue;
                if (code > cnt) throw bad("dictionary code out of range");
                out[i] = words[(int) code - 1];
            }
            return new ColumnData(name, DataType.STR, out, null);
        }
        if (dtype == 4 && t == 4) {
            byte[] bm = nulls(c, n);
            int nn = nonNull(bm, n);
            int w = (int) u(d, c.pos, 2);
            c.pos += 2;
            if (w % 2 != 0 || (w == 0 && nn > 0)) throw bad("bad hex width");
            int h = w / 2;
            if ((long) c.left() != (long) nn * h) throw bad("hex payload length mismatch");
            String[] out = new String[n];
            char[] hex = "0123456789abcdef".toCharArray();
            for (int i = 0; i < n; i++) {
                if (isNull(bm, i)) continue;
                char[] s = new char[w];
                for (int j = 0; j < h; j++) {
                    int b = d[c.pos + j] & 0xFF;
                    s[2 * j] = hex[b >>> 4];
                    s[2 * j + 1] = hex[b & 15];
                }
                c.pos += h;
                out[i] = new String(s);
            }
            return new ColumnData(name, DataType.STR, out, null);
        }
        if (t > 9) throw bad("unknown transform " + t);
        throw bad("transform " + t + " is not valid for dtype " + dtype);
    }

    // ── stages (spec 7) ──────────────────────────────────────────────────────

    private static byte[] unstage(byte[] p, int stage, String name) {
        if (stage == 0) return p;
        if (stage > 3) throw bad("unknown stage " + stage);
        Cursor c = new Cursor(p);
        long raw = c.varint();
        if (raw < 0 || raw > MAX_RAW) throw bad("implausible decoded size");
        byte[] body = java.util.Arrays.copyOfRange(p, c.pos, p.length);
        byte[] out;
        if (stage == 1) {
            if (raw > (long) body.length * 256 + 1024) throw bad("LZ4 claims implausible decoded size");
            out = lz4Block(body, (int) raw);
        } else if (stage == 2) {
            out = hzSegmented(body, (int) raw);
        } else {
            try {
                out = Zstd.decompress(body, (int) raw);
            } catch (NoClassDefFoundError e) {
                throw bad("this file uses zstd compression, but the zstd-jni library is not on the class path (add com.github.luben:zstd-jni)");
            } catch (RuntimeException | UnsatisfiedLinkError e) {
                throw bad("ZSTD: " + e.getMessage());
            }
        }
        if (out.length != raw) throw bad("decoded stage length mismatch");
        return out;
    }

    static byte[] lz4Block(byte[] src, int n) {
        byte[] dst = new byte[n];
        int i = 0, o = 0;
        try {
            while (i < src.length) {
                int tok = src[i++] & 0xFF;
                int lit = tok >>> 4;
                if (lit == 15) { int b; do { b = src[i++] & 0xFF; lit += b; } while (b == 255); }
                if (lit > src.length - i || lit > n - o) throw bad("LZ4: literal run beyond bounds");
                System.arraycopy(src, i, dst, o, lit);
                i += lit; o += lit;
                if (i >= src.length) break;
                int off = (src[i] & 0xFF) | (src[i + 1] & 0xFF) << 8;
                i += 2;
                if (off == 0 || off > o) throw bad("LZ4: bad match offset");
                int ml = tok & 15;
                if (ml == 15) { int b; do { b = src[i++] & 0xFF; ml += b; } while (b == 255); }
                ml += 4;
                if (ml > n - o) throw bad("LZ4: output longer than declared");
                for (int k = 0; k < ml; k++, o++) dst[o] = dst[o - off];
            }
        } catch (ArrayIndexOutOfBoundsException e) {
            throw bad("LZ4: truncated block");
        }
        if (o != n) throw bad("LZ4: decoded length mismatch");
        return dst;
    }

    // ── hz (spec 7.1) ────────────────────────────────────────────────────────

    private static final int[] LBASE = {3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258};
    private static final int[] LEXTRA = {0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0};
    private static final int SEGMENT = 8 << 20;

    private static final class Bits {
        final byte[] b; int pos; long acc; int n;
        Bits(byte[] b, int pos) { this.b = b; this.pos = pos; }
        void need(int k) {
            while (n < k) { acc |= (long) (pos < b.length ? b[pos] & 0xFF : 0) << n; pos++; n += 8; }
        }
        int get(int k) {
            if (k == 0) return 0;
            need(k);
            int v = (int) (acc & ((1L << k) - 1));
            acc >>>= k; n -= k;
            return v;
        }
        boolean overrun() { return (long) pos * 8 - n > (long) b.length * 8; }
    }

    private static int[] hzTable(int[] lens) {
        int[] count = new int[16];
        for (int l : lens) count[l]++;
        count[0] = 0;
        int[] next = new int[16];
        int code = 0;
        for (int b = 1; b < 16; b++) { code = (code + count[b - 1]) << 1; next[b] = code; }
        long kraft = 0;
        for (int l : lens) if (l > 0) kraft += 1L << (15 - l);
        if (kraft > 1L << 15) throw bad("hz: oversubscribed code");
        int[] t = new int[1 << 15];
        for (int s = 0; s < lens.length; s++) {
            int l = lens[s];
            if (l == 0) continue;
            int rev = Integer.reverse(next[l]++) >>> (32 - l);
            for (int idx = rev; idx < t.length; idx += 1 << l) t[idx] = (s << 4) | l;
        }
        return t;
    }

    private static int[] hzLengths(Bits r, int count) {
        int[] out = new int[count];
        int k = 0;
        while (k < count) {
            int v = r.get(4);
            if (v == 0) {
                int run = r.get(4) + 1;
                if (k + run > count) throw bad("hz: bad zero run");
                k += run;
            } else {
                out[k++] = v;
            }
            if (r.overrun()) throw bad("hz: truncated");
        }
        return out;
    }

    static byte[] hz(byte[] in, int maxLen) {
        long olen = 0; int shift = 0, p = 0;
        while (true) {
            if (p >= in.length) throw bad("hz: truncated header");
            int b = in[p++] & 0xFF;
            olen |= (long) (b & 0x7F) << shift;
            if ((b & 0x80) == 0) break;
            shift += 7;
            if (shift > 56) throw bad("hz: bad length");
        }
        if (olen > maxLen || olen > (long) in.length * 1100 + 64) throw bad("hz: implausible length");
        byte[] out = new byte[(int) olen];
        if (olen == 0) return out;
        int o = 0;
        Bits r = new Bits(java.util.Arrays.copyOfRange(in, p, in.length), 0);
        while (true) {
            int last = r.get(1);
            int[] lt = hzTable(hzLengths(r, 286));
            int[] dt = hzTable(hzLengths(r, 40));
            while (true) {
                r.need(15);
                int e = lt[(int) (r.acc & 0x7FFF)];
                int l = e & 15;
                if (l == 0) throw bad("hz: invalid literal code");
                r.acc >>>= l; r.n -= l;
                int s = e >>> 4;
                if (s < 256) {
                    if (o >= olen) throw bad("hz: output longer than declared");
                    out[o++] = (byte) s;
                } else if (s == 256) {
                    break;
                } else {
                    int k = s - 257;
                    if (k >= 29) throw bad("hz: bad length symbol");
                    int len = LBASE[k] + r.get(LEXTRA[k]);
                    r.need(15);
                    int de = dt[(int) (r.acc & 0x7FFF)];
                    int dl = de & 15;
                    if (dl == 0) throw bad("hz: invalid distance code");
                    r.acc >>>= dl; r.n -= dl;
                    int c = de >>> 4;
                    long dd = c < 4 ? c : (1L << (c / 2)) + ((long) (c & 1) << (c / 2 - 1)) + r.get(c / 2 - 1);
                    long dist = dd + 1;
                    if (dist > o) throw bad("hz: distance beyond output");
                    if (len > olen - o) throw bad("hz: output longer than declared");
                    for (int j = 0; j < len; j++, o++) out[o] = out[(int) (o - dist)];
                }
                if (r.overrun()) throw bad("hz: truncated stream");
            }
            if (last == 1) break;
        }
        if (o != olen) throw bad("hz: output length mismatch");
        return out;
    }

    static byte[] hzSegmented(byte[] in, int total) {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        int p = 0, segs = 0;
        while (p < in.length) {
            long l = 0; int shift = 0;
            while (true) {
                if (p >= in.length) throw bad("hz: truncated frame");
                int b = in[p++] & 0xFF;
                l |= (long) (b & 0x7F) << shift;
                if ((b & 0x80) == 0) break;
                shift += 7;
                if (shift > 56) throw bad("hz: bad frame length");
            }
            if (l > in.length - p) throw bad("hz: truncated segment");
            byte[] seg = hz(java.util.Arrays.copyOfRange(in, p, p + (int) l), SEGMENT);
            out.write(seg, 0, seg.length);
            p += (int) l;
            if (++segs > (long) total + 1) throw bad("hz: too many segments");
        }
        if (segs != (int) (((long) total + SEGMENT - 1) / SEGMENT)) throw bad("hz: segment count mismatch");
        if (out.size() != total) throw bad("hz: total length mismatch");
        return out.toByteArray();
    }
}
