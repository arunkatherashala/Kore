//! `verify = 'all'` must not change queries running at the same time in the process (docs/VERIFY_RACE.md).
//! Own test binary: E2 and E4 read process-wide switches.

use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::{testing, KqlContext, VerifyMode};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

static SERIAL: Mutex<()> = Mutex::new(());
fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn ctx(n: usize) -> KqlContext {
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column { name: "id".into(), data: ColumnData::Int64((0..n as i64).map(Some).collect()) },
            Column { name: "g".into(), data: ColumnData::Int64((0..n as i64).map(|i| Some(i * 7919 % 13)).collect()) },
            Column {
                name: "x".into(),
                data: ColumnData::Float64(
                    (0..n).map(|i| if i % 13 == 0 { None } else { Some((i * 31 % 101) as f64 * 0.25) }).collect(),
                ),
            },
            Column {
                name: "s".into(),
                data: ColumnData::Str((0..n).map(|i| Some(format!("k{}", i * 17 % 5))).collect()),
            },
            Column {
                name: "d".into(),
                data: ColumnData::Str(
                    (0..n).map(|i| Some(format!("2024-{:02}-{:02}", i % 12 + 1, i * 3 % 28 + 1))).collect(),
                ),
            },
        ])
        .unwrap(),
    );
    c.register(
        "u",
        DataBlock::new(vec![
            Column { name: "k".into(), data: ColumnData::Int64((0..13).map(Some).collect()) },
            Column { name: "nm".into(), data: ColumnData::Str((0..13).map(|i| Some(format!("n{i}"))).collect()) },
        ])
        .unwrap(),
    );
    c
}

/// Every query has a total order, so answers compare cell by cell.
const QS: [&str; 7] = [
    "SELECT id, ROW_NUMBER() OVER (PARTITION BY g ORDER BY d, id) AS rn FROM t ORDER BY id",
    "SELECT id, RANK() OVER (PARTITION BY s ORDER BY d DESC, x) AS r, SUM(g) OVER (PARTITION BY s ORDER BY id) AS sg FROM t ORDER BY id",
    "SELECT id, LAG(id) OVER (PARTITION BY g, s ORDER BY d, x, id) AS p FROM t ORDER BY id",
    "SELECT g, s, COUNT(*) AS n, SUM(id) AS si, MIN(d) AS md FROM t WHERE x > 3 GROUP BY g, s ORDER BY g, s",
    "SELECT u.nm, COUNT(*) AS n, MAX(t.id) AS m FROM t JOIN u ON t.g = u.k WHERE t.d >= '2024-03-01' GROUP BY u.nm ORDER BY u.nm",
    "SELECT id FROM (SELECT id, ROW_NUMBER() OVER (PARTITION BY g ORDER BY x DESC, id) AS rn FROM t) q WHERE rn <= 3 ORDER BY id",
    "SELECT COUNT(*) AS n, SUM(id) AS s FROM t WHERE g > 2 AND s <> 'k1'",
];

fn text(b: &DataBlock) -> Vec<String> {
    b.columns
        .iter()
        .map(|c| format!("{}:{:?}", c.name, (0..b.num_rows).map(|r| c.data.get_value(r)).collect::<Vec<_>>()))
        .collect()
}

/// Stops the background threads also when an assertion fails.
struct Stop<'a>(&'a AtomicBool);
impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[test]
fn e1_other_queries_are_not_disturbed() {
    let _g = serial();
    let plain = ctx(6_000);
    let truth: Vec<Vec<String>> = QS.iter().map(|q| text(&plain.query(q).unwrap())).collect();
    let checked = ctx(1_500);
    checked.set_verify(VerifyMode::All);
    let stop = AtomicBool::new(false);
    let bad: Mutex<Vec<String>> = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        s.spawn(|| {
            while !stop.load(Ordering::SeqCst) {
                for q in QS {
                    if let Err(e) = checked.query(q) {
                        bad.lock().unwrap().push(format!("verified: {e}: {q}"));
                    }
                }
            }
        });
        let _stop = Stop(&stop);
        let hs: Vec<_> = (0..4)
            .map(|w| {
                let (plain, truth, bad) = (&plain, &truth, &bad);
                s.spawn(move || {
                    for i in 0..70 {
                        let k = (i + w) % QS.len();
                        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| plain.query(QS[k])));
                        let why = match r {
                            Err(_) => "panic".to_string(),
                            Ok(Err(e)) => format!("error {e}"),
                            Ok(Ok(b)) if text(&b) != truth[k] => "wrong answer".to_string(),
                            Ok(Ok(_)) => continue,
                        };
                        bad.lock().unwrap().push(format!("{why}: {}", QS[k]));
                    }
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
    });
    let bad = bad.into_inner().unwrap();
    assert!(bad.is_empty(), "{} disturbed queries, first: {}", bad.len(), bad[0]);
    assert!(checked.verify_stats().checked > 0);
    assert_eq!(
        (checked.verify_stats().mismatches, checked.verify_stats().reference_errors),
        (0, 0),
        "{:?}",
        checked.verify_log().first()
    );
}

#[test]
fn e2_switches_never_change_for_other_threads() {
    let _g = serial();
    let checked = ctx(1_500);
    checked.set_verify(VerifyMode::All);
    let stop = AtomicBool::new(false);
    let (reads, seen) = (AtomicUsize::new(0), AtomicUsize::new(0));
    std::thread::scope(|s| {
        s.spawn(|| {
            while !stop.load(Ordering::SeqCst) {
                reads.fetch_add(1, Ordering::Relaxed);
                if !testing::active_switches().is_empty() {
                    seen.fetch_add(1, Ordering::Relaxed);
                }
            }
        });
        let _stop = Stop(&stop);
        while reads.load(Ordering::Relaxed) == 0 {
            std::thread::yield_now();
        }
        for _ in 0..5 {
            for q in QS {
                checked.query(q).unwrap();
            }
        }
    });
    assert_eq!(seen.load(Ordering::Relaxed), 0, "of {} reads", reads.load(Ordering::Relaxed));
}

#[test]
fn e3_two_verified_sessions_at_once() {
    let _g = serial();
    std::thread::scope(|s| {
        for _ in 0..2 {
            s.spawn(|| {
                let c = ctx(1_500);
                c.set_verify(VerifyMode::All);
                for _ in 0..5 {
                    for q in QS {
                        c.query(q).unwrap();
                    }
                }
                let st = c.verify_stats();
                assert_eq!(
                    (st.checked, st.mismatches, st.reference_errors),
                    (5 * QS.len() as u64, 0, 0),
                    "{:?}",
                    c.verify_log().first()
                );
            });
        }
    });
}

#[test]
fn e4_switches_set_by_the_caller_survive() {
    let _g = serial();
    let c = ctx(1_500);
    c.set_verify(VerifyMode::All);
    testing::set_no_laws(true);
    c.query(QS[3]).unwrap();
    let on = testing::active_switches();
    testing::set_no_laws(false);
    assert_eq!(on, "no_laws");
}
