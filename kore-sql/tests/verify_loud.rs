//! Verify mode never answers silently when the reference path fails (docs/VERIFY_EVIDENCE.md V1-V4).

use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::{selfcheck, KqlContext, VerifyMode};

fn ctx() -> KqlContext {
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![Column { name: "a".into(), data: ColumnData::Int64((0..100).map(Some).collect()) }])
            .unwrap(),
    );
    c
}

const Q: &str = "SELECT SUM(a) AS s FROM t WHERE a > 3";

fn loud(fail: &str) {
    let c = ctx();
    c.set_verify(VerifyMode::All);
    selfcheck::fail_reference_for_test(Some(fail));
    let r = c.query(Q);
    selfcheck::fail_reference_for_test(None);
    let e = r.expect_err("a failed reference path must not answer").to_string();
    assert!(e.contains("not verified"), "{e}");
    let st = c.verify_stats();
    assert_eq!((st.checked, st.mismatches, st.reference_errors), (1, 0, 1));
    assert_eq!(c.verify_log()[0].kind, "reference_error");
}

#[test]
fn v1_reference_error_is_an_error() {
    loud("injected failure");
}

#[test]
fn v2_reference_panic_is_an_error() {
    loud("panic");
}

#[test]
fn v3_unchecked_statements_are_not_affected() {
    let c = ctx();
    selfcheck::fail_reference_for_test(Some("injected failure"));
    assert!(c.query(Q).is_ok());
    c.set_verify(VerifyMode::Sample(0.0));
    assert!(c.query(Q).is_ok());
    selfcheck::fail_reference_for_test(None);
}

#[test]
fn v4_record_states_what_was_checked() {
    let c = ctx();
    c.set_evidence(true);
    let status = |c: &KqlContext, q: &str| {
        c.query(q).unwrap();
        c.last_evidence().unwrap().verification
    };
    assert_eq!(status(&c, Q), "not_verified_off");
    c.set_verify(VerifyMode::Sample(0.0));
    assert_eq!(status(&c, Q), "not_verified_not_sampled");
    c.set_verify(VerifyMode::All);
    assert_eq!(status(&c, Q), "verified");
    assert_eq!(status(&c, "SELECT a FROM t LIMIT 3"), "shape_only");
    assert_eq!(status(&c, "SELECT RAND() AS r FROM t LIMIT 1"), "not_verified_ineligible");
    selfcheck::fail_reference_for_test(Some("injected failure"));
    assert!(c.query(Q).is_err());
    selfcheck::fail_reference_for_test(None);
    assert!(c.last_evidence().is_none());
}
