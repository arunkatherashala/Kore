package com.github.arunkatherashala.kore;

import org.junit.Test;

import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

import static org.junit.Assert.*;

/** Java canonical reader against tests/fixtures/canonical (digests) and the refusal rules of the spec. */
public class KoreCanonicalReaderTest {

    private static Path repo() {
        Path p = Paths.get("").toAbsolutePath();
        while (p != null && !Files.isDirectory(p.resolve("tests").resolve("fixtures").resolve("canonical"))) p = p.getParent();
        assertNotNull("repository root with tests/fixtures/canonical", p);
        return p;
    }

    private static Path fixtures() { return repo().resolve("tests").resolve("fixtures").resolve("canonical"); }

    private static long fnv(long h, byte[] b) {
        for (byte x : b) { h ^= (x & 0xFF); h *= 0x100000001b3L; }
        return h;
    }

    private static byte[] le(long v, int n) {
        byte[] b = new byte[n];
        for (int i = 0; i < n; i++) b[i] = (byte) (v >>> (8 * i));
        return b;
    }

    static String esc(String s) {
        StringBuilder out = new StringBuilder();
        s.codePoints().forEach(c -> {
            boolean ws = (c >= 0x09 && c <= 0x0D) || c == 0x20 || c == 0x85 || c == 0xA0 || c == 0x1680
                || (c >= 0x2000 && c <= 0x200A) || c == 0x2028 || c == 0x2029 || c == 0x202F || c == 0x205F || c == 0x3000;
            if (c == '\\') out.append("\\\\");
            else if (c < 0x20 || c == 0x7F || (c >= 0x80 && c <= 0x9F) || ws || "#=|[]".indexOf(c) >= 0)
                out.append(c < 0x100 ? String.format("\\x%02x", c) : c < 0x10000 ? String.format("\\u%04x", c) : String.format("\\U%08x", c));
            else out.appendCodePoint(c);
        });
        return out.toString();
    }

    static List<String> digest(DataBlock b) {
        List<String> out = new ArrayList<>();
        out.add("rows " + b.getNumRows());
        for (ColumnData c : b.getColumns()) {
            long h = 0xcbf29ce484222325L;
            int nulls = 0;
            Object[] vals = (Object[]) c.getData();
            String ty = c.getType() == DataType.I64 ? "i64" : c.getType() == DataType.F64 ? "f64" : c.getType() == DataType.BOOL ? "bool" : "str";
            for (Object v : vals) {
                if (v == null) { nulls++; h = fnv(h, new byte[]{0}); continue; }
                h = fnv(h, new byte[]{1});
                if (v instanceof Long) h = fnv(h, le((Long) v, 8));
                else if (v instanceof Double) {
                    double d = (Double) v;
                    h = fnv(h, le(Double.isNaN(d) ? 0x7FF8000000000001L : Double.doubleToRawLongBits(d), 8));
                } else if (v instanceof Boolean) h = fnv(h, new byte[]{(byte) ((Boolean) v ? 1 : 0)});
                else {
                    byte[] s = ((String) v).getBytes(StandardCharsets.UTF_8);
                    h = fnv(h, le(s.length, 4));
                    h = fnv(h, s);
                }
            }
            out.add(esc(c.getName()) + " " + ty + " " + nulls + " " + String.format("%016x", h));
        }
        return out;
    }

    static Map<String, List<String>> pinned() throws Exception {
        Map<String, List<String>> out = new LinkedHashMap<>();
        List<String> cur = null;
        for (String line : Files.readAllLines(fixtures().resolve("expected.txt"), StandardCharsets.UTF_8)) {
            if (line.startsWith("#") || line.trim().isEmpty()) continue;
            if (line.startsWith("== ")) { cur = new ArrayList<>(); out.put(line.split(" ")[1], cur); }
            else cur.add(line);
        }
        return out;
    }

    @Test
    public void everyCanonicalFixtureDecodesToItsDigest() throws Exception {
        Map<String, List<String>> want = pinned();
        assertEquals(10, want.size());
        for (Map.Entry<String, List<String>> e : want.entrySet()) {
            DataBlock b = KoreCanonicalReader.readFile(fixtures().resolve(e.getKey()));
            assertEquals(e.getKey(), e.getValue(), digest(b));
        }
    }

    @Test
    public void edgeValuesAndProjection() throws Exception {
        byte[] f = Files.readAllBytes(fixtures().resolve("types_edge.kore"));
        DataBlock b = KoreCanonicalReader.read(f);
        Long[] i = (Long[]) b.getColumn("i").getData();
        assertEquals(Long.valueOf(Long.MIN_VALUE), i[1]);
        assertEquals(Long.valueOf((1L << 53) + 1), i[3]);
        assertNull(i[5]);
        Double[] d = (Double[]) b.getColumn("f").getData();
        assertTrue(Double.isNaN(d[1]));
        assertEquals(Double.doubleToRawLongBits(-0.0), Double.doubleToRawLongBits(d[2]));
        assertEquals("line\nbreak", ((String[]) b.getColumn("s").getData())[3]);
        DataBlock p = KoreCanonicalReader.read(Files.readAllBytes(fixtures().resolve("table_auto.kore")), Arrays.asList("s", "i"));
        assertEquals("s", p.getColumns().get(0).getName());
        assertEquals(2, p.getNumColumns());
        assertEquals("kore-3", KoreCanonicalReader.detectLayout(f));
    }

    private static void refused(byte[] data, String mustContain) {
        try {
            KoreCanonicalReader.read(data);
            fail("expected a refusal containing '" + mustContain + "'");
        } catch (KoreCanonicalReader.KoreFormatException e) {
            assertTrue(e.getMessage(), e.getMessage().contains(mustContain));
        }
    }

    private static byte[] replace(byte[] data, String from, String to) {
        String s = new String(data, StandardCharsets.ISO_8859_1);
        assertTrue(from, s.contains(from));
        return s.replaceFirst(java.util.regex.Pattern.quote(from), to).getBytes(StandardCharsets.ISO_8859_1);
    }

    @Test
    public void refusals() throws Exception {
        byte[] f = Files.readAllBytes(fixtures().resolve("types_edge.kore"));
        int off = Integer.parseInt(new String(f, 13, 10, StandardCharsets.US_ASCII));
        refused(replace(f, "# Layout: kore-3", "# Layout: kore-9"), "kore-9");
        refused(replace(f, "# Layout: kore-3", "# Layout: native"), "native");
        refused(replace(f, "# Layout: kore-3", "# Layoff: kore-3"), "legacy");
        refused(replace(f, "# Rows: 8", "# Rows: 9"), "disagrees");
        refused(replace(f, "#   i I64", "#   i F64"), "disagrees");
        refused(replace(f, "KORE2 offset=", "KORE2 offset:"), "malformed");
        byte[] g = f.clone(); g[off - 3] ^= 1; refused(g, "marker");
        g = Arrays.copyOf(f, f.length + 1); refused(g, "trailing");
        for (int cut = 0; cut < f.length; cut++) {
            try { KoreCanonicalReader.read(Arrays.copyOf(f, cut)); fail("cut " + cut); }
            catch (KoreCanonicalReader.KoreFormatException expected) { /* refused */ }
        }
        for (int i = off; i < f.length; i++) {
            g = f.clone(); g[i] ^= 1;
            try { KoreCanonicalReader.read(g); fail("flipped byte " + i); }
            catch (KoreCanonicalReader.KoreFormatException expected) { /* refused */ }
        }
        refused(Files.readAllBytes(repo().resolve("conformance").resolve("default.kore")), "version 2");
        refused(Files.readAllBytes(repo().resolve("kore-python").resolve("fixtures").resolve("legacy_v3.kore")), "legacy");
        refused(new byte[]{'K', 'O', 'R', 'E', 2, 0, 0, 0, 1, 0, 0, 0}, "standalone");
        refused("PAR1".getBytes(StandardCharsets.US_ASCII), "not a KORE file");
    }

    @Test
    public void refusalFixturesAreRefusedLoudly() throws Exception {
        java.nio.file.Path dir = fixtures().resolve("refusals");
        int n = 0;
        try (java.util.stream.Stream<java.nio.file.Path> s = Files.list(dir)) {
            for (java.nio.file.Path p : (Iterable<java.nio.file.Path>) s.filter(x -> x.toString().endsWith(".kore"))::iterator) {
                try { KoreCanonicalReader.read(Files.readAllBytes(p)); fail(p + " was read"); }
                catch (KoreCanonicalReader.KoreFormatException e) { assertTrue(e.getMessage().length() > 0); }
                n++;
            }
        }
        assertTrue(n >= 5);
        refused(Files.readAllBytes(dir.resolve("unknown_escape.kore")), "header escape");
    }

    @Test
    public void packedTransformsDecodeToTheSameTableAsTheAutoFixture() throws Exception {
        List<String> want = pinned().get("table_auto.kore");
        assertNotNull(want);
        Path dir = fixtures().resolve("packed");
        int n = 0;
        try (java.util.stream.Stream<Path> s = Files.list(dir)) {
            for (Path p : (Iterable<Path>) s.filter(x -> x.toString().endsWith(".kore"))::iterator) {
                assertEquals(p.getFileName().toString(), want, digest(KoreCanonicalReader.readFile(p)));
                n++;
            }
        }
        assertEquals(7, n);
        DataBlock b = KoreCanonicalReader.readFile(dir.resolve("packed_delta_i64.kore"));
        Long[] i = (Long[]) b.getColumn("i").getData();
        assertEquals(Long.valueOf(Long.MIN_VALUE), i[0]);
        assertEquals(Long.valueOf(Long.MAX_VALUE), i[1]);
    }

    @Test
    public void damagedPackedFilesAreRefused() throws Exception {
        for (String name : new String[]{"packed_i64.kore", "packed_delta_i64.kore", "packed_dict_str.kore"}) {
            byte[] f = Files.readAllBytes(fixtures().resolve("packed").resolve(name));
            int off = Integer.parseInt(new String(f, 13, 10, StandardCharsets.US_ASCII));
            refused(Arrays.copyOf(f, f.length + 1), "trailing");
            for (int cut = 0; cut < f.length; cut += 7) {
                try { KoreCanonicalReader.read(Arrays.copyOf(f, cut)); fail(name + " cut " + cut); }
                catch (KoreCanonicalReader.KoreFormatException expected) { /* refused */ }
            }
            for (int i = off; i < f.length; i += 3) {
                byte[] g = f.clone(); g[i] ^= 1;
                try { KoreCanonicalReader.read(g); fail(name + " flipped byte " + i); }
                catch (KoreCanonicalReader.KoreFormatException expected) { /* refused */ }
            }
        }
    }
}
