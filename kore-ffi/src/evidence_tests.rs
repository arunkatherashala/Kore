use super::*;

fn tmp(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("kore_evidence_ffi_{tag}_{}", std::process::id()));
    std::fs::remove_dir_all(&d).ok();
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn replay_from_the_stored_record_alone() {
    let d = tmp("replay");
    let data = d.join("t");
    std::fs::create_dir_all(&data).unwrap();
    // two synthetic Parquet objects under one prefix
    let mut w = KqlContext::new();
    let part = |lo: i64, hi: i64| {
        DataBlock::new(vec![
            Column { name: "k".into(), data: ColumnData::Int64((lo..hi).map(|i| Some(i % 7)).collect()) },
            Column { name: "v".into(), data: ColumnData::Float64((lo..hi).map(|i| Some(i as f64 * 0.1)).collect()) },
        ])
        .unwrap()
    };
    w.register("p0", part(0, 600));
    w.register("p1", part(600, 1000));
    w.register("p9", part(5, 9));
    let copy = |w: &KqlContext, t: &str, name: &str| {
        w.query(&format!("COPY {t} TO '{}'", data.join(name).to_string_lossy().replace('\\', "/"))).unwrap();
    };
    copy(&w, "p0", "part-0.parquet");
    copy(&w, "p1", "part-1.parquet");
    let url = data.to_string_lossy().replace('\\', "/");
    let mut ctx = KqlContext::new();
    let def = kore_coord::scan::PrefixScan::default();
    let args = |filter: Option<String>| evidence_ffi::PrefixArgs {
        url: &url,
        columns: None,
        filter,
        threads: 2,
        prune: true,
        tail_guess: def.tail_guess,
        cache_dir: None,
        flags: 0,
    };
    evidence_ffi::load_prefix(&mut ctx, "t", &args(None)).unwrap();
    evidence_ffi::load_prefix(&mut ctx, "tf", &args(Some("k = 1".into()))).unwrap();
    ctx.query("SET evidence = on").unwrap();
    let ev_dir = d.join("ev");
    ctx.query(&format!("SET evidence_dir = '{}'", ev_dir.to_string_lossy().replace('\\', "/"))).unwrap();
    for sql in [
        "SELECT k, sum(v) AS s, count(*) AS n FROM t GROUP BY k ORDER BY k",
        "SELECT t.k, count(*) FROM t JOIN tf ON t.k = tf.k GROUP BY t.k",
    ] {
        ctx.query(sql).unwrap();
        let rec = ctx.last_evidence().unwrap();
        assert!(rec.inputs.iter().all(|i| i.source.kind == "parquet_prefix"));
        assert_eq!(rec.inputs.iter().find(|i| i.table == "t").unwrap().source.files.len(), 2);
        let p = d.join("one.kore");
        ctx.save_last_evidence(&p).unwrap();
        let back = kore_sql::evidence::load(&p).unwrap();
        assert_eq!(back, rec);
        assert_eq!(evidence_ffi::replay_evidence(&back).unwrap(), rec.result_hash, "{sql}");
    }
    let stored: Vec<_> = std::fs::read_dir(&ev_dir).unwrap().flatten().collect();
    assert_eq!(stored.len(), 2);
    assert!(stored.iter().all(|e| e.path().extension().is_some_and(|x| x == "kore")));
    // C ABI
    let cp = CString::new(stored[0].path().to_string_lossy().into_owned()).unwrap();
    let j = unsafe { kore_evidence_replay(cp.as_ptr()) };
    assert!(!j.is_null());
    let s = unsafe { CStr::from_ptr(j) }.to_string_lossy().into_owned();
    unsafe { kore_free_string(j) };
    assert!(s.contains("\"same\":true"), "{s}");
    // the inputs changed (one more object): replay refuses instead of hashing other data
    let rec = ctx.last_evidence().unwrap();
    copy(&w, "p9", "part-9.parquet");
    let e = evidence_ffi::replay_evidence(&rec).unwrap_err();
    assert!(e.contains("files differ"), "{e}");
    // a table registered from memory is reported, not replayed
    ctx.register(
        "m",
        DataBlock::new(vec![Column { name: "a".into(), data: ColumnData::Int64(vec![Some(1)]) }]).unwrap(),
    );
    ctx.query("SELECT a FROM m").unwrap();
    assert!(evidence_ffi::replay_evidence(&ctx.last_evidence().unwrap()).unwrap_err().contains("no replayable source"));
    std::fs::remove_dir_all(&d).ok();
}
