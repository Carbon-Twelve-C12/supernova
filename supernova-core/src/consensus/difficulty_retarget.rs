//! Deterministic integer difficulty adjustment (ADR-0012: LWMA-1 + legacy epoch mode).
//!
//! A block's difficulty is a compact ("nBits") encoding of a 256-bit target; the
//! block is valid only if its hash is `<=` that target. This module is the
//! SINGLE, INTEGER-ONLY source of truth for "what `bits` does the chain require
//! at a given height" — shared by the validator (block accept) and the miner so
//! they can never disagree.
//!
//! There is **no floating point anywhere on this path**. `f64` rounds
//! differently across platforms (x87 vs SSE, fma contraction), which would fork
//! the chain; the legacy `f64` engines must not be reachable from consensus.
//!
//! ## ADR-0012 Fair-Launch Difficulty Adjustment (Zawy LWMA-1)
//! On mainnet and testnet (`lwma_window == 60`), difficulty adjusts on **every
//! block** for `height >= 2` using a Linearly Weighted Moving Average over the
//! trailing `k = min(height - 1, N)` solve intervals in 512-bit integer space:
//! - Solve times are clamped to `[1, 6 * T]` seconds (`T = 150s`).
//! - Per-block target step is clamped to `[prev_target / 2, prev_target * 2]`
//!   so no single manipulated timestamp can swing difficulty beyond 2x, while
//!   sustained hashrate surges or drops converge smoothly within ~30-60 minutes.
//! - Targets never exceed `pow_limit_bits` (minimum difficulty floor).
//!
//! Regtest (`lwma_window == 0`) retains fixed-interval epoch retargeting so
//! deterministic epoch boundary unit tests continue to run without modification.

use uint::construct_uint;

construct_uint! {
    /// 256-bit difficulty target.
    pub struct Target256(4);
}
construct_uint! {
    /// 512-bit intermediate so target sums and scalings never overflow.
    struct Wide512(8);
}

/// Per-network retarget parameters — the one place block-time, interval, LWMA
/// window, and the minimum-difficulty floor are defined, so miner and validator
/// share them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetargetParams {
    /// Target seconds per block.
    pub target_block_time: u64,
    /// Blocks per legacy epoch period (used when `lwma_window == 0`).
    pub interval: u64,
    /// Easiest permitted compact target (the maximum target / minimum difficulty).
    pub pow_limit_bits: u32,
    /// Trailing window size `N` for per-block LWMA-1 adjustment (`0` = legacy epoch mode).
    pub lwma_window: u64,
}

impl RetargetParams {
    /// Mainnet (ADR-0012): 150 s blocks, per-block LWMA-1 (`N = 60`),
    /// `0x1d7fffff` floor (~33.5M hashes/block; genesis starts harder at `0x1d0fffff`).
    pub const fn mainnet() -> Self {
        Self {
            target_block_time: 150,
            interval: 2016,
            pow_limit_bits: 0x1d7f_ffff,
            lwma_window: 60,
        }
    }

    /// Testnet (ADR-0012): 150 s blocks, identical LWMA-1 (`N = 60`) algorithm,
    /// easy `0x1e0fffff` floor for CPU testing.
    pub const fn testnet() -> Self {
        Self {
            target_block_time: 150,
            interval: 2016,
            pow_limit_bits: 0x1e0f_ffff,
            lwma_window: 60,
        }
    }

    /// Regtest: fast 30 s blocks, short 144-block epoch periods (`lwma_window = 0`),
    /// easy `0x207fffff` floor for fast local unit tests.
    pub const fn regtest() -> Self {
        Self {
            target_block_time: 30,
            interval: 144,
            pow_limit_bits: 0x207f_ffff,
            lwma_window: 0,
        }
    }

    /// Total target time for one legacy epoch period (`block_time * interval`).
    fn target_timespan(&self) -> u64 {
        self.target_block_time.saturating_mul(self.interval)
    }
}

/// Decode a compact `bits` field into its 256-bit target, using the SAME layout
/// as `BlockHeader::target()` / `meets_target` (`coefficient * 256^(exponent-3)`,
/// little-endian). Over-range exponents (`> 32`) decode to zero, exactly as the
/// header decoder does — a zero target is unmineable and is rejected upstream.
pub fn decode_target(bits: u32) -> Target256 {
    let exponent = (bits >> 24) & 0xff;
    let coefficient = Target256::from((bits & 0x00ff_ffff) as u64);
    if exponent <= 3 {
        coefficient >> ((8 * (3 - exponent)) as usize)
    } else if exponent <= 32 {
        coefficient << ((8 * (exponent - 3)) as usize)
    } else {
        Target256::zero()
    }
}

/// Encode a 256-bit target into its CANONICAL compact `bits` form (Bitcoin's
/// `GetCompact`): a 3-byte mantissa in `[0x008000, 0x7fffff]` with the
/// `0x00800000` sign bit forced clear by bumping the exponent. Being canonical
/// is what lets the equality gate `block.bits == required_bits` work — miner and
/// validator independently compute the identical compact for the same target.
pub fn target_to_compact(target: Target256) -> u32 {
    let nbits = target.bits();
    let mut size = ((nbits + 7) / 8) as u32;
    let mut compact: u32 = if size <= 3 {
        (target.low_u64() << (8 * (3 - size))) as u32
    } else {
        (target >> ((8 * (size as usize - 3)) as usize)).low_u64() as u32
    };
    if compact & 0x0080_0000 != 0 {
        compact >>= 8;
        size += 1;
    }
    compact | (size << 24)
}

/// True iff `bits` decodes to a mineable target no easier than the network floor:
/// non-zero and `<= pow_limit` target. The accept path rejects anything else.
pub fn target_within_limit(bits: u32, params: &RetargetParams) -> bool {
    let target = decode_target(bits);
    !target.is_zero() && target <= decode_target(params.pow_limit_bits)
}

fn widen(x: &Target256) -> Wide512 {
    let mut le = [0u8; 64];
    x.to_little_endian(&mut le[..32]);
    Wide512::from_little_endian(&le)
}

fn narrow(x: &Wide512) -> Target256 {
    let mut le = [0u8; 64];
    x.to_little_endian(&mut le);
    Target256::from_little_endian(&le[..32])
}

/// Compute the required compact `bits` for `height` under Zawy LWMA-1 (`ADR-0012`).
///
/// `window` must contain `(timestamp, bits)` pairs ordered **oldest to newest**
/// along the candidate block's own ancestry ending at its parent (`height - 1`),
/// with length `min(height, lwma_window + 1)`.
///
/// - At `height == 0` or `height == 1` (or `< 2` headers), returns the parent's
///   `bits` (clamped to `pow_limit_bits`) because no solve interval exists yet.
/// - For `height >= 2`, computes the linearly-weighted moving average over the
///   `k = window.len() - 1` trailing solve intervals in 512-bit integer space,
///   clamped to `[prev_target / 2, prev_target * 2]` and `<= pow_limit`.
pub fn lwma_required_bits(
    height: u64,
    window: &[(u64, u32)],
    params: &RetargetParams,
) -> u32 {
    let pow_limit = decode_target(params.pow_limit_bits);
    let pow_limit_wide = widen(&pow_limit);

    let Some(&(_, parent_bits)) = window.last() else {
        return params.pow_limit_bits;
    };

    if height <= 1 || window.len() < 2 || params.lwma_window == 0 || params.target_block_time == 0 {
        let parent_target = decode_target(parent_bits);
        if parent_target.is_zero() || parent_target > pow_limit {
            return params.pow_limit_bits;
        }
        return target_to_compact(parent_target);
    }

    let max_k = params.lwma_window as usize;
    let effective = if window.len() > max_k + 1 {
        &window[window.len() - (max_k + 1)..]
    } else {
        window
    };
    let k = effective.len() - 1;
    let max_solvetime = params.target_block_time.saturating_mul(6).max(1);

    let mut weighted_solvetime: u128 = 0;
    let mut sum_target = Wide512::zero();

    for i in 1..=k {
        let (prev_ts, _) = effective[i - 1];
        let (curr_ts, curr_bits) = effective[i];
        let solvetime = curr_ts.saturating_sub(prev_ts).clamp(1, max_solvetime);
        weighted_solvetime = weighted_solvetime.saturating_add((i as u128) * (solvetime as u128));
        sum_target += widen(&decode_target(curr_bits));
    }

    let k_u128 = k as u128;
    let target_weighted = (params.target_block_time as u128) * k_u128 * (k_u128 + 1) / 2;
    let denom = Wide512::from(k_u128) * Wide512::from(target_weighted);
    if denom.is_zero() {
        return params.pow_limit_bits;
    }

    let mut next = (sum_target * Wide512::from(weighted_solvetime)) / denom;

    // Anti-manipulation per-block step clamp: [prev / 2, prev * 2]
    let prev_wide = widen(&decode_target(parent_bits));
    let one = Wide512::from(1u64);
    if !prev_wide.is_zero() {
        let min_step = (prev_wide / Wide512::from(2u64)).max(one);
        let max_step = prev_wide * Wide512::from(2u64);
        if next < min_step {
            next = min_step;
        } else if next > max_step {
            next = max_step;
        }
    }

    if next > pow_limit_wide {
        next = pow_limit_wide;
    }
    if next.is_zero() {
        next = one;
    }

    target_to_compact(narrow(&next))
}

/// Compute the new compact target after a legacy epoch period.
fn retarget(prev_bits: u32, actual_timespan: u64, params: &RetargetParams) -> u32 {
    let target_timespan = params.target_timespan();
    if target_timespan == 0 {
        return prev_bits;
    }
    let clamped = actual_timespan.clamp(target_timespan / 4, target_timespan * 4);

    let old = decode_target(prev_bits);
    let pow_limit = decode_target(params.pow_limit_bits);

    let mut scaled = widen(&old) * Wide512::from(clamped) / Wide512::from(target_timespan);
    let pow_limit_wide = widen(&pow_limit);
    if scaled > pow_limit_wide {
        scaled = pow_limit_wide;
    }
    target_to_compact(narrow(&scaled))
}

/// Legacy epoch-boundary `required_bits` (used when `params.lwma_window == 0`).
pub fn required_bits(
    height: u64,
    prev_bits: u32,
    boundary_timestamps: Option<(u64, u64)>,
    params: &RetargetParams,
) -> u32 {
    if height > 0 && params.interval > 0 && height % params.interval == 0 {
        if let Some((first_ts, last_ts)) = boundary_timestamps {
            return retarget(prev_bits, last_ts.saturating_sub(first_ts), params);
        }
    }
    prev_bits
}

#[cfg(test)]
mod tests {
    use super::*;

    const MID_BITS: u32 = 0x1d00_ffff;

    #[test]
    fn compact_roundtrips_canonically() {
        for &bits in &[0x1d00_ffffu32, 0x1d0f_ffff, 0x1d7f_ffff, 0x1e0f_ffff, 0x207f_ffff] {
            let target = decode_target(bits);
            let canon = target_to_compact(target);
            assert_eq!(decode_target(canon), target, "bits {:#x} target round-trip", bits);
            assert_eq!(
                target_to_compact(decode_target(canon)),
                canon,
                "canonical form idempotent for {:#x}",
                bits
            );
        }
    }

    #[test]
    fn lwma_is_exact_fixed_point_at_target_block_time() {
        let p = RetargetParams::mainnet();
        let start_bits = 0x1d0f_ffff;
        let window: Vec<(u64, u32)> = (0..=60)
            .map(|i| (1_800_000_000 + i * p.target_block_time, start_bits))
            .collect();
        let next = lwma_required_bits(61, &window, &p);
        assert_eq!(next, start_bits, "steady 150s blocks must keep target unchanged");
    }

    #[test]
    fn lwma_tightens_rapidly_against_instamine_burst() {
        let p = RetargetParams::mainnet();
        let mut chain: Vec<(u64, u32)> = vec![(1_800_000_000, 0x1d0f_ffff)];
        // Simulate an attacker mining blocks every 5 seconds (30x too fast)
        for h in 1u64..=15 {
            let bits = lwma_required_bits(h, &chain, &p);
            let ts = chain.last().unwrap().0 + 5;
            chain.push((ts, bits));
        }
        let initial_target = decode_target(0x1d0f_ffff);
        let final_target = decode_target(chain.last().unwrap().1);
        // After just 15 fast blocks, difficulty must be dramatically harder (>100x tighter target)
        assert!(
            final_target * Target256::from(100u64) < initial_target,
            "LWMA must raise difficulty >100x within 15 fast blocks (initial={:#x}, final={:#x})",
            0x1d0f_ffffu32,
            chain.last().unwrap().1
        );
    }

    #[test]
    fn lwma_recovers_smoothly_when_hashrate_drops_and_respects_floor() {
        let p = RetargetParams::mainnet();
        let start_bits = 0x1c00_ffff; // much harder than mainnet floor 0x1d7fffff
        let mut chain: Vec<(u64, u32)> = vec![(1_800_000_000, start_bits)];
        // Blocks arrive every 900s (6x too slow)
        for h in 1u64..=20 {
            let bits = lwma_required_bits(h, &chain, &p);
            let ts = chain.last().unwrap().0 + 900;
            chain.push((ts, bits));
        }
        let final_bits = chain.last().unwrap().1;
        assert!(
            decode_target(final_bits) > decode_target(start_bits),
            "slow blocks must relax difficulty"
        );
        assert!(
            target_within_limit(final_bits, &p),
            "relaxed difficulty must never become easier than pow_limit"
        );
    }

    #[test]
    fn lwma_handles_non_monotonic_timestamps_without_panic() {
        let p = RetargetParams::mainnet();
        let window = vec![
            (1_800_001_000, 0x1d0f_ffff),
            (1_800_000_500, 0x1d0f_ffff), // inverted timestamp
            (1_800_000_500, 0x1d0f_ffff), // duplicate timestamp
        ];
        let next = lwma_required_bits(3, &window, &p);
        assert!(target_within_limit(next, &p));
        // Clamped to 1s solve times -> tighter target (up to 2x per block)
        assert!(decode_target(next) < decode_target(0x1d0f_ffff));
    }

    #[test]
    fn retarget_raises_difficulty_when_blocks_came_fast() {
        let p = RetargetParams::regtest();
        let target_span = p.target_timespan();
        let next = retarget(MID_BITS, target_span / 2, &p);
        assert!(decode_target(next) < decode_target(MID_BITS));
    }

    #[test]
    fn retarget_lowers_difficulty_when_blocks_came_slow() {
        let p = RetargetParams::regtest();
        let target_span = p.target_timespan();
        let next = retarget(MID_BITS, target_span * 2, &p);
        assert!(decode_target(next) > decode_target(MID_BITS));
    }

    #[test]
    fn retarget_clamps_to_4x_in_both_directions() {
        let p = RetargetParams::regtest();
        let target_span = p.target_timespan();
        let fast_extreme = retarget(MID_BITS, 1, &p);
        let fast_quarter = retarget(MID_BITS, target_span / 4, &p);
        assert_eq!(fast_extreme, fast_quarter);

        let slow_extreme = retarget(MID_BITS, target_span * 100, &p);
        let slow_quad = retarget(MID_BITS, target_span * 4, &p);
        assert_eq!(slow_extreme, slow_quad);
    }

    #[test]
    fn retarget_never_drops_below_pow_limit() {
        let p = RetargetParams::testnet();
        let next = retarget(p.pow_limit_bits, p.target_timespan() * 10, &p);
        assert_eq!(next, p.pow_limit_bits);
    }

    #[test]
    fn required_bits_unchanged_off_boundary() {
        let p = RetargetParams::regtest();
        assert_eq!(required_bits(1, MID_BITS, Some((0, 999_999)), &p), MID_BITS);
        assert_eq!(required_bits(p.interval - 1, MID_BITS, None, &p), MID_BITS);
    }

    #[test]
    fn required_bits_retargets_on_boundary() {
        let p = RetargetParams::regtest();
        let fast = p.target_timespan() / 2;
        let got = required_bits(p.interval, MID_BITS, Some((0, fast)), &p);
        assert!(decode_target(got) < decode_target(MID_BITS));
        assert_eq!(required_bits(0, MID_BITS, Some((0, fast)), &p), MID_BITS);
    }

    #[test]
    fn mainnet_genesis_bits_are_within_mainnet_pow_limit() {
        let p = RetargetParams::mainnet();
        assert!(target_within_limit(0x1d0f_ffff, &p));
        assert!(decode_target(0x1d0f_ffff) < decode_target(p.pow_limit_bits));
    }
}
