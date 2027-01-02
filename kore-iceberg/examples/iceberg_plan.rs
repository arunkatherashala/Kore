//! Plan a snapshot of an Iceberg table and print what it holds next to the totals the writer
//! recorded in the snapshot summary (a check of manifest reading on real tables).
//!
//! cargo run --release -p kore-iceberg --features s3 --example iceberg_plan -- s3://bucket/path/metadata/00001-x.metadata.json
//! A local metadata path works without the feature.

use kore_iceberg::table::{self, SnapshotSel, CONTENT_EQUALITY_DELETES, CONTENT_POSITION_DELETES};
use kore_object_store::ObjectStore;
use std::sync::Arc;

fn main() {
    let url = std::env::args().nth(1).expect("metadata.json URL or path");
    let (store, key, bucket): (Arc<dyn ObjectStore>, String, Option<String>) = match url.strip_prefix("s3://") {
        Some(rest) => {
            let (b, k) = rest.split_once('/').expect("s3://bucket/key");
            #[cfg(feature = "s3")]
            {
                (
                    Arc::new(kore_object_store::S3Store::connect("https://s3.amazonaws.com", b, "us-east-1")),
                    k.to_string(),
                    Some(b.to_string()),
                )
            }
            #[cfg(not(feature = "s3"))]
            {
                let _ = (b, k);
                panic!("build with --features s3")
            }
        }
        None => (Arc::new(kore_object_store::LocalStore::new("/")), url.clone(), None),
    };
    let t0 = std::time::Instant::now();
    let meta = table::TableMetadata::parse(&String::from_utf8(store.get(&key).expect("read metadata")).unwrap())
        .expect("parse metadata");
    let key_of = |p: &str| -> Result<String, kore_core::KoreError> {
        match (&bucket, p.strip_prefix("s3://").or_else(|| p.strip_prefix("s3a://"))) {
            (Some(b), Some(rest)) => rest
                .strip_prefix(&format!("{b}/"))
                .map(str::to_string)
                .ok_or_else(|| kore_core::KoreError::InvalidArgument(format!("{p} is not in bucket {b}"))),
            _ => Ok(p.to_string()),
        }
    };
    let plan =
        table::plan_files(store.as_ref(), &meta, &SnapshotSel::Current, &key_of, &|_, _| true, &|_| true, 64, None)
            .expect("plan");
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    // where the time goes: fetching the manifests vs decoding them
    {
        let snap = meta.snapshot(&SnapshotSel::Current).unwrap().unwrap();
        let list = table::parse_manifest_list(
            &store.get(&key_of(snap.manifest_list.as_ref().unwrap()).unwrap()).unwrap(),
            snap.sequence_number,
        )
        .unwrap();
        let t1 = std::time::Instant::now();
        let bytes: Vec<Vec<u8>> = std::thread::scope(|s| {
            let hs: Vec<_> = list
                .iter()
                .map(|m| {
                    let st = store.clone();
                    let k = key_of(&m.path).unwrap();
                    s.spawn(move || st.get(&k).unwrap())
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let fetch = t1.elapsed().as_secs_f64() * 1e3;
        let t2 = std::time::Instant::now();
        let entries: usize = list
            .iter()
            .zip(&bytes)
            .map(|(m, b)| table::parse_manifest(b, m, meta.spec(m.spec_id).unwrap(), &|_| true).unwrap().len())
            .sum();
        let decode = t2.elapsed().as_secs_f64() * 1e3;
        let t3 = std::time::Instant::now();
        let none: usize = list
            .iter()
            .zip(&bytes)
            .map(|(m, b)| table::parse_manifest(b, m, meta.spec(m.spec_id).unwrap(), &|_| false).unwrap().len())
            .sum();
        let skip = t3.elapsed().as_secs_f64() * 1e3;
        println!("manifests {} bytes {} entries {entries}: fetch {fetch:.0} ms (parallel), decode all {decode:.0} ms, decode with every file pruned {skip:.0} ms ({none} kept) (one thread)",
                 list.len(), bytes.iter().map(|b| b.len()).sum::<usize>());
    }
    let pos: Vec<_> = plan.delete_files.iter().filter(|f| f.content == CONTENT_POSITION_DELETES).collect();
    let eq: i64 =
        plan.delete_files.iter().filter(|f| f.content == CONTENT_EQUALITY_DELETES).map(|f| f.record_count).sum();
    let got = [
        ("total-data-files", plan.data_files.len() as i64),
        ("total-delete-files", plan.delete_files.len() as i64),
        ("total-records", plan.data_files.iter().map(|f| f.record_count).sum()),
        ("total-files-size", plan.data_files.iter().chain(plan.delete_files.iter()).map(|f| f.file_size).sum()),
        ("total-position-deletes", pos.iter().map(|f| f.record_count).sum()),
        ("total-equality-deletes", eq),
    ];
    let snap = meta.snapshot(&SnapshotSel::Current).unwrap().unwrap();
    println!(
        "snapshot {} format v{} manifests {} schema {} fields, planned in {ms:.0} ms",
        snap.id,
        meta.format_version,
        plan.manifests,
        plan.schema.fields.len()
    );
    let mut all_ok = true;
    for (k, v) in got {
        let want = snap.summary.iter().find(|(s, _)| s == k).map(|(_, x)| x.clone()).unwrap_or_else(|| "-".into());
        let ok = want == "-" || want == v.to_string();
        all_ok &= ok;
        println!("{k:24} planned {v:>16}  summary {want:>16}  {}", if ok { "ok" } else { "DIFFERENT" });
    }
    println!("{}", if all_ok { "MATCH" } else { "MISMATCH" });
}
