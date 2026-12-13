use super::*;

#[test]
fn epoch_zero() {
    assert_eq!(from_epoch_millis(0).unwrap(), "1970-01-01T00:00:00.000Z");
}

#[test]
fn known_date() {
    assert_eq!(
        from_epoch_millis(1_777_055_537_123).unwrap(),
        "2026-04-24T18:32:17.123Z"
    );
}

#[test]
fn leap_year_feb_29() {
    assert_eq!(
        from_epoch_millis(951_782_400_000).unwrap(),
        "2000-02-29T00:00:00.000Z"
    );
}

#[test]
fn end_of_year_2024() {
    assert_eq!(
        from_epoch_millis(1_735_689_599_999).unwrap(),
        "2024-12-31T23:59:59.999Z"
    );
}

#[test]
fn rejects_dates_after_last_rfc3339_millisecond() {
    assert_eq!(
        from_epoch_millis(253_402_300_799_999).unwrap(),
        "9999-12-31T23:59:59.999Z"
    );
    for millis in [253_402_300_800_000, u64::MAX] {
        assert!(matches!(
            from_epoch_millis(millis),
            Err(TimestampError::OutOfRange)
        ));
    }
}

#[test]
fn pre_epoch_clock_retains_its_source() {
    use std::error::Error;
    let time = UNIX_EPOCH - std::time::Duration::from_millis(1);
    let error = from_system_time(time).unwrap_err();
    assert!(error.source().unwrap().is::<std::time::SystemTimeError>());
}

#[test]
fn system_time_truncates_submillisecond_precision() {
    let time = UNIX_EPOCH + std::time::Duration::from_nanos(1_999_999);
    assert_eq!(from_system_time(time).unwrap(), "1970-01-01T00:00:00.001Z");
}

#[test]
fn now_returns_valid_rfc3339() {
    let ts = now_rfc3339_millis().unwrap();
    assert_eq!(ts.len(), 24);
    assert!(ts.ends_with('Z'));
    assert_eq!(&ts[4..5], "-");
    assert_eq!(&ts[7..8], "-");
    assert_eq!(&ts[10..11], "T");
    assert_eq!(&ts[13..14], ":");
    assert_eq!(&ts[16..17], ":");
    assert_eq!(&ts[19..20], ".");
}
