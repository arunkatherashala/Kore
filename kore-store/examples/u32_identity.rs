//! Byte-identity / read-back harness for the u8 -> u32 dictionary-code change (docs/U32_CODES.md).
//!
//! Compiles against both kore-core versions (u8 codes, NULL 0xFF; u32 codes, NULL u32::MAX): the code
//! type is inferred from `ColumnData::StrDict`.
//!
//!   u32_identity write <dir>             write every case with every writer, plus a dump of each file
//!                                        read back and digests.txt
//!   u32_identity compare <old> <new>     (new build) bytes of every old file equal the new file; the
//!                                        new build reads every old file to the old build's dump; wide
//!                                        cases equal their plain-Str twin and read back losslessly
//!   u32_identity readcheck <dir>         (any build) read every file in <dir>, compare with its dump

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use kore_core::{Column, ColumnData, DataBlock};
use kore_store::{dict::DictSet, CompactOptions, KoreReader, KoreWriter, RuleOptions, WriteOptions};

trait Code: Copy {
    fn from_u32(x: u32) -> Self;
    fn null() -> Self;
    fn to_u64(self) -> u64;
}
// (u8: a code of 255 or more only occurs in the wide cases, which are built and then dropped on the u8 build)
impl Code for u8 {
    fn from_u32(x: u32) -> Self {
        if x < 255 {
            x as u8
        } else {
            0
        }
    }
    fn null() -> Self {
        u8::MAX
    }
    fn to_u64(self) -> u64 {
        self as u64
    }
}
impl Code for u32 {
    fn from_u32(x: u32) -> Self {
        x
    }
    fn null() -> Self {
        u32::MAX
    }
    fn to_u64(self) -> u64 {
        self as u64
    }
}

fn elem_size<T>(_: &[T]) -> usize {
    std::mem::size_of::<T>()
}
fn code_width() -> usize {
    let c = ColumnData::StrDict { codes: vec![], dict: vec![] };
    match &c {
        ColumnData::StrDict { codes, .. } => elem_size(codes),
        _ => unreachable!(),
    }
}
fn mk_codes<T: Code>(v: &[Option<u32>]) -> Vec<T> {
    v.iter().map(|c| c.map_or(T::null(), T::from_u32)).collect()
}
fn is_null_code<T: Code>(c: T) -> bool {
    c.to_u64() == T::null().to_u64()
}

fn sd(name: &str, codes: &[Option<u32>], dict: Vec<String>) -> Column {
    Column { name: name.into(), data: ColumnData::StrDict { codes: mk_codes(codes), dict } }
}
fn words(n: usize, pfx: &str) -> Vec<String> {
    (0..n).map(|i| format!("{pfx}{i:05}")).collect()
}
/// rows codes: cycle over `distinct` values (all used), NULL every `null_every` rows (0 = never)
fn cyc(rows: usize, distinct: usize, null_every: usize) -> Vec<Option<u32>> {
    (0..rows)
        .map(|i| {
            if null_every > 0 && i % null_every == 3 {
                None
            } else if distinct == 0 {
                None
            } else {
                Some(((i * 7 + i / 3) % distinct) as u32)
            }
        })
        .collect()
}
fn strs(rows: usize, distinct: usize, null_every: usize, pfx: &str) -> Vec<Option<String>> {
    cyc(rows, distinct, null_every).into_iter().map(|c| c.map(|c| format!("{pfx}{c:05}"))).collect()
}
fn block(cols: Vec<Column>) -> DataBlock {
    let n = cols.first().map_or(0, |c| c.data.len());
    DataBlock { columns: cols, num_rows: n }
}

struct Case {
    name: &'static str,
    block: DataBlock,
    wide: bool,
}

fn cases(width: usize) -> Vec<Case> {
    let mut v = Vec::new();
    let mut add = |name: &'static str, b: DataBlock, wide: bool| {
        if !wide || width == 4 {
            v.push(Case { name, block: b, wide });
        }
    };
    // ---- representable with u8 codes ----
    add("sd_rows0", block(vec![sd("c", &[], vec![])]), false);
    add("sd_1", block(vec![sd("c", &cyc(10, 1, 0), words(1, "v"))]), false);
    add("sd_1_nulls_3000", block(vec![sd("c", &cyc(3000, 1, 4), words(1, "v"))]), false);
    add(
        "sd_2_small",
        block(vec![sd("c", &[Some(1), Some(0), None, Some(1), Some(0)], vec!["red".into(), "green".into()])]),
        false,
    );
    add("sd_254_nulls", block(vec![sd("c", &cyc(2000, 254, 9), words(254, "k"))]), false);
    add("sd_255_nulls", block(vec![sd("c", &cyc(2000, 255, 9), words(255, "k"))]), false);
    add("sd_255_nonull_600", block(vec![sd("c", &cyc(600, 255, 0), words(255, "k"))]), false);
    add("sd_allnull_1500", block(vec![sd("c", &vec![None; 1500], words(1, "x"))]), false);
    add("sd_emptydict_nulls", block(vec![sd("c", &vec![None; 50], vec![])]), false);
    add("sd_dict300_codes_lt255", block(vec![sd("c", &cyc(1200, 200, 11), words(300, "u"))]), false);
    add(
        "sd_emptystr_unicode",
        block(vec![sd(
            "c",
            &cyc(1100, 4, 5),
            vec!["".into(), "a,b".into(), "\u{e9}t\u{e9}".into(), "line\nbreak".into()],
        )]),
        false,
    );
    add("sd_badcode", block(vec![sd("c", &[Some(0), Some(100), None, Some(2), Some(1)], words(3, "b"))]), false);
    add("sd_40_70000", block(vec![sd("c", &cyc(70_000, 40, 13), words(40, "region-"))]), false);
    add("str_lowcard_1500", block(vec![Column::str_col("s", strs(1500, 3, 10, "a"))]), false);
    add("str_254_2000", block(vec![Column::str_col("s", strs(2000, 254, 0, "t"))]), false);
    add("str_255_2000", block(vec![Column::str_col("s", strs(2000, 255, 7, "t"))]), false);
    add("str_short_600", block(vec![Column::str_col("s", strs(600, 5, 6, "q"))]), false);
    {
        let n = 3000;
        add(
            "mixed",
            block(vec![
                Column::int64("id", (0..n as i64).map(Some).collect()),
                Column::int64(
                    "u",
                    (0..n as i64).map(|i| if i % 17 == 0 { None } else { Some((i * 7919) % 1000) }).collect(),
                ),
                Column::int64("id2", (0..n as i64).map(|i| Some(i * 2 + 5)).collect()),
                Column::float64("f", (0..n).map(|i| Some((i % 7) as f64 * 0.25)).collect()),
                Column::float64("g", (0..n).map(|i| if i % 11 == 0 { None } else { Some(i as f64 / 3.0) }).collect()),
                Column::bool_col("b", (0..n).map(|i| if i % 5 == 0 { None } else { Some(i % 2 == 0) }).collect()),
                Column::str_col("s", strs(n, 40, 8, "s")),
                Column::str_col("s_many", strs(n, 2900, 0, "m")),
                sd("d10", &cyc(n, 10, 6), words(10, "d")),
                sd("d255", &cyc(n, 255, 0), words(255, "e")),
            ]),
            false,
        );
    }
    // ---- not representable with u8 codes (a code of 255 or more) or not framed by the u8 block ----
    add("w_sd_256", block(vec![sd("c", &cyc(1000, 256, 9), words(256, "w"))]), true);
    add("w_sd_300", block(vec![sd("c", &cyc(1500, 300, 0), words(300, "w"))]), true);
    add("w_sd_5000", block(vec![sd("c", &cyc(12_000, 5000, 13), words(5000, "id-"))]), true);
    add("w_sd_70000", block(vec![sd("c", &cyc(140_017, 70_000, 13), words(70_000, "id-"))]), true);
    add(
        "w_sd_code255_once",
        block(vec![sd(
            "c",
            &(0..1200).map(|i| Some(if i == 600 { 255 } else { (i % 3) as u32 })).collect::<Vec<_>>(),
            words(256, "z"),
        )]),
        true,
    );
    // ---- x_: the u8 type holds it, but the u8 block cannot frame an entry of 64 KiB or more (u16 length):
    // the old build writes it (truncated length) and does not read it back; both builds write it, the new one
    // must read it back losslessly
    add(
        "x_sd_bigentry",
        block(vec![sd("c", &cyc(1100, 3, 7), vec!["x".repeat(70_000), "y".into(), "z".into()])]),
        false,
    );
    add(
        "x_str_bigentry_1500",
        block(vec![Column::str_col(
            "s",
            cyc(1500, 3, 7)
                .into_iter()
                .map(|c| c.map(|c| if c == 0 { "x".repeat(70_000) } else { format!("v{c}") }))
                .collect(),
        )]),
        false,
    );
    {
        let n = 2000;
        add(
            "w_mixed",
            block(vec![
                Column::int64("id", (0..n as i64).map(Some).collect()),
                Column::int64("id2", (0..n as i64).map(|i| Some(i * 2 + 5)).collect()),
                sd("d10", &cyc(n, 10, 6), words(10, "d")),
                sd("wide", &cyc(n, 1500, 17), words(1500, "w")),
                Column::str_col("s", strs(n, 40, 8, "s")),
            ]),
            true,
        );
    }
    v
}

/// The same block with every dictionary column the u8 block cannot hold expanded to plain Str.
fn expanded(b: &DataBlock) -> DataBlock {
    let cols = b
        .columns
        .iter()
        .map(|c| match &c.data {
            ColumnData::StrDict { codes, dict } => {
                let fits = dict.len() <= u16::MAX as usize
                    && dict.iter().all(|e| e.len() <= u16::MAX as usize)
                    && codes.iter().all(|&k| is_null_code(k) || k.to_u64() < 255);
                if fits {
                    c.clone()
                } else {
                    Column::str_col(&c.name, (0..codes.len()).map(|i| c.data.get_str(i).map(String::from)).collect())
                }
            }
            _ => c.clone(),
        })
        .collect();
    DataBlock { columns: cols, num_rows: b.num_rows }
}

const PW: &[u8] = b"harness-pw";
const WRITERS: &[&str] = &[
    "v2",
    "v2_none",
    "v2_full",
    "v2_strlen",
    "v2_shuffle",
    "file",
    "v3_auto",
    "v3_plain",
    "v4",
    "v4_quick",
    "v4_many",
    "v5",
    "v6",
    "v6_within",
    "rowgroups",
    "vlog",
    "enc",
    "versioned",
];

fn with_env<R>(k: &str, v: &str, f: impl FnOnce() -> R) -> R {
    std::env::set_var(k, v);
    let r = f();
    std::env::remove_var(k);
    r
}

fn write_with(w: &str, b: &DataBlock, tmp: &Path) -> Result<Vec<u8>, String> {
    let e = |x: kore_core::KoreError| x.to_string();
    Ok(match w {
        "v2" => KoreWriter::to_bytes(b),
        "v2_none" => with_env("KORE_READABLE_MODE", "none", || KoreWriter::to_bytes(b)),
        "v2_full" => with_env("KORE_READABLE_MODE", "full", || KoreWriter::to_bytes(b)),
        "v2_strlen" => with_env("KORE_STR_LENGTHS", "1", || KoreWriter::to_bytes(b)),
        "v2_shuffle" => with_env("KORE_SHUFFLE", "1", || KoreWriter::to_bytes(b)),
        "file" => {
            KoreWriter::write_file(tmp, b).map_err(|x| x.to_string())?;
            let d = std::fs::read(tmp).map_err(|x| x.to_string())?;
            std::fs::remove_file(tmp).ok();
            d
        }
        "v3_auto" => KoreWriter::to_bytes_with(b, &WriteOptions::auto()).map_err(e)?,
        "v3_plain" => KoreWriter::to_bytes_with(b, &WriteOptions::plain()).map_err(e)?,
        "v4" => KoreWriter::to_bytes_compact(b, &CompactOptions::default()).map_err(e)?,
        "v4_quick" => KoreWriter::to_bytes_compact(b, &CompactOptions::quick()).map_err(e)?,
        "v4_many" => {
            let o = CompactOptions::default();
            KoreWriter::to_bytes_compact_many(&[(b, &o), (b, &o)]).map_err(e)?.swap_remove(1)
        }
        "v5" => KoreWriter::to_bytes_compact(b, &CompactOptions::default().with_compact_directory(true)).map_err(e)?,
        "v6" => KoreWriter::to_bytes_rules(b, &RuleOptions::default()).map_err(e)?,
        "v6_within" => KoreWriter::to_bytes_rules(b, &RuleOptions::default().within_only()).map_err(e)?,
        "rowgroups" => kore_store::rowgroups::write(b, 700).map_err(e)?,
        "vlog" => kore_store::versioned::append_version(None, b, 1_700_000_000_000).map_err(e)?,
        "enc" => KoreWriter::to_bytes_encrypted(b, PW)?,
        "versioned" => KoreWriter::to_bytes_versioned(b, 7),
        _ => unreachable!(),
    })
}

/// Bytes to compare: encrypted files after decryption, versioned files with the timestamp masked.
fn comparable(w: &str, d: &[u8]) -> Vec<u8> {
    match w {
        "enc" => KoreReader::decrypt_blob(d, PW).unwrap_or_else(|x| format!("ERR {x}").into_bytes()),
        "versioned" if d.len() >= 24 => {
            let mut v = d.to_vec();
            let l = v.len();
            v[l - 24..l - 16].fill(0);
            v
        }
        _ => d.to_vec(),
    }
}

fn read(w: &str, d: &[u8]) -> Result<DataBlock, String> {
    if w == "enc" {
        KoreReader::from_bytes_decrypt(d, PW).map_err(|x| x.to_string())
    } else {
        KoreReader::from_bytes(d).map_err(|x| x.to_string())
    }
}

/// Canonical text: per column name, in-memory variant, dictionary and codes (NULL = N), then every value.
fn dump(r: &Result<DataBlock, String>) -> String {
    let b = match r {
        Ok(b) => b,
        Err(e) => return format!("ERR {e}\n"),
    };
    let mut s = format!("rows {}\n", b.num_rows);
    for c in &b.columns {
        let variant = match &c.data {
            ColumnData::Int64(_) => "i64",
            ColumnData::Float64(_) => "f64",
            ColumnData::Bool(_) => "bool",
            ColumnData::Str(_) => "str",
            ColumnData::StrDict { .. } => "str_dict",
        };
        writeln!(s, "col {:?} {variant} len {}", c.name, c.data.len()).unwrap();
        if let ColumnData::StrDict { codes, dict } = &c.data {
            writeln!(s, " dict {dict:?}").unwrap();
            let cs: Vec<String> =
                codes.iter().map(|&k| if is_null_code(k) { "N".into() } else { k.to_u64().to_string() }).collect();
            writeln!(s, " codes {}", cs.join(",")).unwrap();
        }
        s.push_str(&values(&c.data));
    }
    s
}

/// Values only (independent of Str vs StrDict).
fn values(d: &ColumnData) -> String {
    let mut s = String::new();
    for i in 0..d.len() {
        let v = match d {
            ColumnData::Int64(v) => v[i].map_or("N".into(), |x| x.to_string()),
            ColumnData::Float64(v) => v[i].map_or("N".into(), |x| format!("{:016x}", x.to_bits())),
            ColumnData::Bool(v) => v[i].map_or("N".into(), |x| x.to_string()),
            _ => d.get_str(i).map_or("N".into(), |x| format!("{x:?}")),
        };
        s.push_str(&v);
        s.push('\n');
    }
    s
}
fn block_values(b: &DataBlock) -> String {
    b.columns.iter().map(|c| format!("{}:\n{}", c.name, values(&c.data))).collect()
}

fn sha(d: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(d).iter().map(|b| format!("{b:02x}")).collect()
}

fn file_for(dir: &Path, case: &str, w: &str) -> PathBuf {
    dir.join(format!("{case}__{w}.kore"))
}
fn dump_for(dir: &Path, case: &str, w: &str) -> PathBuf {
    dir.join(format!("{case}__{w}.dump.txt"))
}

fn write_all(dir: &Path) -> usize {
    std::fs::create_dir_all(dir).unwrap();
    let width = code_width();
    let tmp = dir.join("_tmp_write_file.kore");
    let mut digests = format!("code width {width}\n");
    let mut lossy = 0;
    for c in cases(width) {
        for &w in WRITERS {
            let r = write_with(w, &c.block, &tmp);
            let (bytes, rd) = match r {
                Ok(d) => {
                    let rd = read(w, &d);
                    (d, rd)
                }
                Err(e) => (format!("WRITE-ERR {e}").into_bytes(), Err(format!("write failed: {e}"))),
            };
            std::fs::write(file_for(dir, c.name, w), &bytes).unwrap();
            std::fs::write(dump_for(dir, c.name, w), dump(&rd)).unwrap();
            let ok = rd.as_ref().map_or(false, |b| block_values(b) == block_values(&c.block));
            if !ok {
                lossy += 1;
            }
            writeln!(
                digests,
                "{}__{} {} {} {}",
                c.name,
                w,
                bytes.len(),
                sha(&comparable(w, &bytes)),
                if ok { "lossless" } else { "NOT-LOSSLESS" }
            )
            .unwrap();
        }
    }
    std::fs::write(dir.join("digests.txt"), &digests).unwrap();
    println!("wrote {dir:?}; read-back not lossless: {lossy}");
    lossy
}

fn compare(old: &Path, new: &Path) -> usize {
    let width = code_width();
    assert_eq!(width, 4, "compare runs on the u32 build");
    let tmp = new.join("_tmp_cmp.kore");
    let (mut same, mut diff, mut readok, mut readbad, mut wide_ok, mut wide_bad) = (0, 0, 0, 0, 0, 0);
    let mut report = String::new();
    for c in cases(width) {
        for &w in WRITERS {
            let nb = std::fs::read(file_for(new, c.name, w)).unwrap();
            if c.name.starts_with("x_") {
                let ob = std::fs::read(file_for(old, c.name, w)).unwrap();
                let twin =
                    write_with(w, &expanded(&c.block), &tmp).unwrap_or_else(|e| format!("WRITE-ERR {e}").into_bytes());
                let back = read(w, &nb);
                let lossless = back.as_ref().map_or(false, |b| block_values(b) == block_values(&c.block));
                let old_back = read(w, &ob);
                let old_lossless = old_back.as_ref().map_or(false, |b| block_values(b) == block_values(&c.block));
                let ok = lossless && comparable(w, &twin) == comparable(w, &nb);
                writeln!(report, "X {}__{w}: old bytes {} new bytes {} identical {}; old file read back by new build lossless {old_lossless}; new file lossless {lossless}, = plain twin {}",
                    c.name, ob.len(), nb.len(), comparable(w, &ob) == comparable(w, &nb), comparable(w, &twin) == comparable(w, &nb)).unwrap();
                if ok {
                    wide_ok += 1;
                } else {
                    wide_bad += 1;
                }
            } else if !c.wide {
                let ob = std::fs::read(file_for(old, c.name, w)).unwrap();
                if comparable(w, &ob) == comparable(w, &nb) {
                    same += 1;
                } else {
                    diff += 1;
                    writeln!(report, "BYTES DIFFER {}__{w} old {} new {}", c.name, ob.len(), nb.len()).unwrap();
                }
                // U4: the new build reads the old file to the old build's dump
                let od = std::fs::read_to_string(dump_for(old, c.name, w)).unwrap();
                let nd = dump(&read(w, &ob));
                let mut ok = od == nd;
                if w != "enc" && w != "versioned" {
                    let rows = KoreReader::from_bytes_rows_with_dicts(&ob, None, 0..c.block.num_rows, &DictSet::new())
                        .map_err(|x| x.to_string());
                    ok &= rows.as_ref().map(|b| block_values(b)) == read(w, &ob).as_ref().map(|b| block_values(b));
                }
                if ok {
                    readok += 1;
                } else {
                    readbad += 1;
                    writeln!(report, "READ DIFFERS {}__{w}", c.name).unwrap();
                }
            } else {
                // U3: bytes equal the plain-Str twin written by the same build and writer; values back losslessly
                let twin =
                    write_with(w, &expanded(&c.block), &tmp).unwrap_or_else(|e| format!("WRITE-ERR {e}").into_bytes());
                let mut ok = comparable(w, &twin) == comparable(w, &nb);
                if !ok {
                    writeln!(report, "WIDE != PLAIN TWIN {}__{w} {} vs {}", c.name, nb.len(), twin.len()).unwrap();
                }
                let back = read(w, &nb);
                let lossless = back.as_ref().map_or(false, |b| block_values(b) == block_values(&c.block));
                if !lossless {
                    writeln!(report, "WIDE NOT LOSSLESS {}__{w}: {:?}", c.name, back.as_ref().err()).unwrap();
                }
                ok &= lossless;
                if ok {
                    wide_ok += 1;
                } else {
                    wide_bad += 1;
                }
            }
        }
    }
    writeln!(report, "byte-identical {same}, differ {diff}; old files read by new = old dump: {readok}, differ {readbad}; wide cases ok {wide_ok}, bad {wide_bad}").unwrap();
    std::fs::write(new.join("compare.txt"), &report).unwrap();
    print!("{report}");
    diff + readbad + wide_bad
}

fn readcheck(dir: &Path) -> usize {
    let (mut ok, mut bad) = (0, 0);
    let mut report = String::new();
    let mut names: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.extension().map_or(false, |x| x == "kore") && !p.file_name().unwrap().to_string_lossy().starts_with('_')
        })
        .collect();
    names.sort();
    for p in names {
        let stem = p.file_stem().unwrap().to_string_lossy().to_string();
        let w = stem.rsplit("__").next().unwrap().to_string();
        let d = std::fs::read(&p).unwrap();
        let want = std::fs::read_to_string(p.with_extension("dump.txt")).unwrap();
        if dump(&read(&w, &d)) == want {
            ok += 1;
        } else {
            bad += 1;
            writeln!(report, "DIFFERS {stem}").unwrap();
        }
    }
    writeln!(report, "readcheck {dir:?} (code width {}): same dump {ok}, differ {bad}", code_width()).unwrap();
    std::fs::write(dir.join(format!("readcheck_w{}.txt", code_width())), &report).unwrap();
    print!("{report}");
    bad
}

fn main() {
    for k in ["KORE_READABLE_MODE", "KORE_READABLE_ROWS", "KORE_SHUFFLE", "KORE_STR_LENGTHS"] {
        std::env::remove_var(k);
    }
    let a: Vec<String> = std::env::args().collect();
    let bad = match a.get(1).map(String::as_str) {
        Some("write") => {
            write_all(Path::new(&a[2]));
            0
        }
        Some("compare") => compare(Path::new(&a[2]), Path::new(&a[3])),
        Some("readcheck") => readcheck(Path::new(&a[2])),
        _ => {
            eprintln!("usage: u32_identity write <dir> | compare <old> <new> | readcheck <dir>");
            2
        }
    };
    std::process::exit(if bad == 0 { 0 } else { 1 });
}
