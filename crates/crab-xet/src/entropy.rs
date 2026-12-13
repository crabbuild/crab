//! Shannon entropy estimation for compressibility probing.

/// Estimates the compressibility of `data` using Shannon entropy.
///
/// Returns a ratio in `[0.0, 1.0]` where `1.0` means incompressible. An empty
/// slice returns `0.0`.
#[must_use]
pub fn entropy_ratio(data: &[u8]) -> f32 {
    let len = data.len();
    if len == 0 {
        return 0.0;
    }

    let mut freq = [0u32; 256];
    for &b in data {
        freq[b as usize] += 1;
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "len fits in f32 for 4 KiB samples"
    )]
    let len_f = len as f32;
    let inv_len = 1.0 / len_f;

    let mut entropy: f32 = 0.0;
    for &count in &freq {
        if count == 0 {
            continue;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "count fits in f32 for 4 KiB samples"
        )]
        let p = count as f32 * inv_len;
        entropy -= p * p.log2();
    }

    (entropy / 8.0).clamp(0.0, 1.0)
}

#[cfg(test)]
#[path = "entropy_tests.rs"]
mod tests;
