import com.github.arunkatherashala.kore.KoreReader;
import java.nio.file.*;
import java.util.*;
import java.util.concurrent.*;

/**
 * Conformance v2, Java reader (KoreReader.fromBytes). Reads ../../manifest.tsv.
 * Prints "RESULT<TAB>java<TAB>fixture<TAB>outcome<TAB>verdict" per row; exit 1 on FAIL or XPASS.
 * Outcomes: accepted (a block was returned), refuse (exception), crash (Error or hang).
 * Encrypted rows are read without a password (Java has no decrypt path), so they must be refused.
 */
public class ConformanceV2 {
    static List<Map<String, String>> tsv(Path p) throws Exception {
        List<String> lines = Files.readAllLines(p);
        String[] head = lines.get(0).split("\t", -1);
        List<Map<String, String>> out = new ArrayList<>();
        for (int i = 1; i < lines.size(); i++) {
            if (lines.get(i).isEmpty()) continue;
            String[] f = lines.get(i).split("\t", -1);
            Map<String, String> m = new HashMap<>();
            for (int j = 0; j < head.length; j++) m.put(head[j], f[j]);
            out.add(m);
        }
        return out;
    }

    static void fnv(long[] h, byte[] d) { for (byte b : d) { h[0] ^= (b & 0xffL); h[0] *= 0x100000001b3L; } }
    static byte[] le(long v, int n) { byte[] o = new byte[n]; for (int i = 0; i < n; i++) o[i] = (byte) (v >>> (8 * i)); return o; }

    /** Same digest text as digests.tsv. No nulls exist in the Java reader's model. */
    static String digest(com.github.arunkatherashala.kore.DataBlock b) {
        StringBuilder out = new StringBuilder("rows " + b.getNumRows());
        for (com.github.arunkatherashala.kore.ColumnData c : b.getColumns()) {
            long[] h = {0xcbf29ce484222325L};
            String ty;
            Object d = c.getData();
            if (d instanceof long[]) { ty = "i64"; for (long v : (long[]) d) { fnv(h, new byte[]{1}); fnv(h, le(v, 8)); } }
            else if (d instanceof double[]) { ty = "f64"; for (double v : (double[]) d) { fnv(h, new byte[]{1}); fnv(h, le(v != v ? 0x7FF8000000000001L : Double.doubleToRawLongBits(v), 8)); } }
            else if (d instanceof boolean[]) { ty = "bool"; for (boolean v : (boolean[]) d) { fnv(h, new byte[]{1}); fnv(h, new byte[]{(byte) (v ? 1 : 0)}); } }
            else { ty = "str"; for (Object o : (List<?>) d) { byte[] u = ((String) o).getBytes(java.nio.charset.StandardCharsets.UTF_8); fnv(h, new byte[]{1}); fnv(h, le(u.length, 4)); fnv(h, u); } }
            out.append(";").append(c.getName()).append(" ").append(ty).append(" 0 ").append(String.format("%016x", h[0]));
        }
        return out.toString();
    }

    /** kore-3 files (envelope with Layout kore-3, or a raw version-3 payload) go to the canonical reader. */
    static boolean isKore3(byte[] bytes) {
        try { String l = com.github.arunkatherashala.kore.KoreCanonicalReader.detectLayout(bytes); return l.equals("kore-3") || l.equals("raw-v3"); }
        catch (RuntimeException e) { return false; }
    }

    /** Same digest text as digests.tsv, for the canonical reader's model (boxed values, nulls as null). */
    static String canonicalDigest(com.github.arunkatherashala.kore.DataBlock b) {
        StringBuilder out = new StringBuilder("rows " + b.getNumRows());
        for (com.github.arunkatherashala.kore.ColumnData c : b.getColumns()) {
            long[] h = {0xcbf29ce484222325L};
            int nulls = 0;
            String ty = c.getType() == com.github.arunkatherashala.kore.DataType.I64 ? "i64"
                : c.getType() == com.github.arunkatherashala.kore.DataType.F64 ? "f64"
                : c.getType() == com.github.arunkatherashala.kore.DataType.BOOL ? "bool" : "str";
            for (Object v : (Object[]) c.getData()) {
                if (v == null) { nulls++; fnv(h, new byte[]{0}); continue; }
                fnv(h, new byte[]{1});
                if (v instanceof Long) fnv(h, le((Long) v, 8));
                else if (v instanceof Double) { double d = (Double) v; fnv(h, le(d != d ? 0x7FF8000000000001L : Double.doubleToRawLongBits(d), 8)); }
                else if (v instanceof Boolean) fnv(h, new byte[]{(byte) ((Boolean) v ? 1 : 0)});
                else { byte[] u = ((String) v).getBytes(java.nio.charset.StandardCharsets.UTF_8); fnv(h, le(u.length, 4)); fnv(h, u); }
            }
            out.append(";").append(c.getName()).append(" ").append(ty).append(" ").append(nulls).append(" ").append(String.format("%016x", h[0]));
        }
        return out.toString();
    }

    static String attempt(byte[] bytes, String kind, String want) {
        ExecutorService ex = Executors.newSingleThreadExecutor(r -> { Thread t = new Thread(r); t.setDaemon(true); return t; });
        Future<String> f = ex.submit(() -> {
            try { String got = isKore3(bytes) ? canonicalDigest(com.github.arunkatherashala.kore.KoreCanonicalReader.read(bytes))
                                              : digest(KoreReader.fromBytes(bytes)); return kind.equals("refuse") ? "accepted" : (got.equals(want) ? "ok" : "wrongdata"); }
            catch (Exception e) { return "refuse"; }
            catch (Throwable t) { return "crash"; }
        });
        try { return f.get(30, TimeUnit.SECONDS); }
        catch (TimeoutException e) { return "crash"; }
        catch (Exception e) { return "crash"; }
        finally { ex.shutdownNow(); }
    }

    public static void main(String[] a) throws Exception {
        Path root = Paths.get(a[0]);
        boolean bad = false;
        Map<String, String> digests = new HashMap<>();
        for (Map<String, String> r : tsv(root.resolve("digests.tsv"))) digests.put(r.get("id"), r.get("digest"));
        for (Map<String, String> row : tsv(root.resolve("manifest.tsv"))) {
            String ideal = row.get("java");
            if (ideal.equals("na")) continue;
            boolean known = Arrays.asList(row.get("known_fail").split(",")).contains("java");
            String outcome = attempt(Files.readAllBytes(root.resolve(row.get("fixture"))), row.get("kind"), digests.get(row.get("digest")));
            boolean met = ideal.equals("either") ? (outcome.equals("ok") || outcome.equals("refuse")) : outcome.equals(ideal);
            String v = met ? (known ? "XPASS" : "PASS") : (known ? "KNOWN-FAIL" : "FAIL");
            System.out.println("RESULT\tjava\t" + row.get("fixture") + "\t" + outcome + "\t" + v);
            if (v.equals("FAIL") || v.equals("XPASS")) bad = true;
        }
        System.exit(bad ? 1 : 0);
    }
}
