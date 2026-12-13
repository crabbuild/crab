use super::*;

#[test]
fn empty_input_returns_zero() {
    assert_eq!(entropy_ratio(&[]), 0.0);
}

#[test]
fn all_zeros_has_low_entropy() {
    let data = vec![0u8; 4096];
    let ratio = entropy_ratio(&data);
    assert!(
        ratio < 0.01,
        "all-zeros entropy ratio should be near 0.0, got {ratio}"
    );
}

#[test]
fn single_byte_value_has_zero_entropy() {
    let data = vec![0xAB; 1024];
    assert_eq!(entropy_ratio(&data), 0.0);
}

#[test]
fn random_bytes_have_high_entropy() {
    let mut data = Vec::with_capacity(4096);
    for _ in 0..16 {
        for b in 0..=255u8 {
            data.push(b);
        }
    }
    let ratio = entropy_ratio(&data);
    assert!(
        ratio > 0.99,
        "uniform distribution should have entropy ratio near 1.0, got {ratio}"
    );
}

#[test]
fn repeated_pattern_has_medium_entropy() {
    let mut data = Vec::with_capacity(4096);
    for _ in 0..2048 {
        data.push(0x00);
        data.push(0xFF);
    }
    let ratio = entropy_ratio(&data);
    assert!(
        ratio > 0.1 && ratio < 0.2,
        "two-value pattern should have entropy ratio ~0.125, got {ratio}"
    );
}

#[test]
fn short_input_works() {
    let ratio = entropy_ratio(&[1, 2, 3, 4]);
    assert!(
        (ratio - 0.25).abs() < 0.01,
        "4 distinct equal-frequency bytes should give ratio ~0.25, got {ratio}"
    );
}
