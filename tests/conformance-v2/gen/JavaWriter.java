import com.github.arunkatherashala.kore.*;
import java.nio.file.*;
import java.util.*;

/** Writes fixtures/java_legacy.kore with the current Java writer (KoreWriter): 100 rows, no nulls. */
public class JavaWriter {
    public static void main(String[] a) throws Exception {
        int n = 100;
        long[] i = new long[n]; double[] f = new double[n]; List<String> s = new ArrayList<>();
        for (int k = 0; k < n; k++) { i[k] = k * 7919L - 1000; f[k] = k / 8.0; s.add("row-" + k); }
        List<ColumnData> cols = new ArrayList<>();
        cols.add(new ColumnData("i", DataType.I64, i, null));
        cols.add(new ColumnData("f", DataType.F64, f, null));
        cols.add(new ColumnData("s", DataType.STR, s, null));
        Files.write(Paths.get(a[0]), KoreWriter.toBytes(new DataBlock(cols, n)));
    }
}
