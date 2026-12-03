use crate::{Result, TimingScan};
const FRAME_MARGIN: u64 = 2;
const MAX_PROBE_RATE: i128 = 1000;
pub const MAX_PROBE_CANDIDATES: i128 = 64;

pub fn duration_frame_limit(
    d: &TimingScan,
    track: &media_webm::Track<'_>,
    interval: Option<u64>,
) -> Result<u64> {
    if let (Some(duration), Some(interval)) = (d.duration, interval) {
        if track.default_duration_ns == 0 {
            // A single packet delta does not establish the frame rate of VFR.
            // Only infer a count ceiling when every declared duration/delta agrees.
            let mut previous = None;
            for packet in d.packets().iter().filter(|p| p.track == track.number) {
                if let Some(ticks) = packet.duration {
                    let ns = ticks.checked_mul(d.scale_ns).ok_or("TIMESTAMP_OVERFLOW")?;
                    if ns != interval {
                        return Ok(500_000);
                    }
                }
                if let Some(last) = previous {
                    let ticks = packet
                        .timestamp
                        .checked_sub(last)
                        .ok_or("TIMESTAMP_OVERFLOW")?;
                    let Ok(ticks) = u64::try_from(ticks) else {
                        return Ok(500_000);
                    };
                    let ns = ticks.checked_mul(d.scale_ns).ok_or("TIMESTAMP_OVERFLOW")?;
                    if ns != interval {
                        return Ok(500_000);
                    }
                }
                previous = Some(packet.timestamp);
            }
        }
        let frames = (duration * d.scale_ns as f64 / interval as f64).ceil();
        if !frames.is_finite() {
            return Err("TIMESTAMP_OVERFLOW: container duration".into());
        }
        return Ok((frames as u64).saturating_add(FRAME_MARGIN).min(500_000));
    }
    // Without Segment Duration or a nominal frame interval there is no
    // independent duration/rate bound. The byte budget and 500k ceiling remain.
    Ok(500_000)
}

/// Probe timing only; Segment Duration and decoded frame count are independent.
/// DefaultDuration wins, then an exact uniform tick interval (>= 3 packets).
/// Otherwise test endpoint-plausible N Hz and N*1000/1001 Hz grids in the
/// inclusive 1..=1000 fps range. Preflight both windows before scanning any
/// grid: more than 64 candidate slots in total (before deduplication) gives
/// unknown. DefaultDuration and exact uniform timing need no candidate search
/// and retain their full range. With P container packets, work is O(C*P), C <= 64,
/// plus O(P) preflight passes, and O(1) extra space. P is already bounded by
/// Demuxer's 256 MiB input / 128 MiB index limits.
/// Test every remaining grid,
/// returning a rate only for one match. Fractional fps is returned as f64
/// (e.g. 30000/1001), not rounded to 29.97 or a neighbouring integer.
/// A grid needs residual spread strictly below one TimestampScale tick and
/// consistent block durations. Symmetric +/- half-tick rounding is deliberately
/// rejected at equality: conservative unknown, never a relaxed extra match.
///
/// Horizon: periods P and Q accumulate one tick T of relative drift after
/// ceil(T/abs(P-Q)) intervals. With unknown quantisation phase, a sufficient
/// phase-independent distinguishing horizon is ceil(2*T/abs(P-Q)) + 1 frames;
/// before that, enumerate both hypotheses rather than trusting the average.
/// For N vs N*1000/1001, abs(P-Q)=1e9/(1000*N) ns: at T=1 ms, 30 vs
/// 30000/1001 needs 61 frames for this bound. Actual grids can separate sooner.
pub fn probe_video_rate<'a>(
    default_ns: u64,
    scale_ns: u64,
    packets: impl Iterator<Item = &'a media_webm::Packet<'a>> + Clone,
) -> Option<f64> {
    probe_video_rate_with_work(default_ns, scale_ns, packets, || {})
}

// The observer lets tests assert the actual number of grid scans, independent
// of machine speed. The no-op production observer is optimised away.
pub fn probe_video_rate_with_work<'a>(
    default_ns: u64,
    scale_ns: u64,
    packets: impl Iterator<Item = &'a media_webm::Packet<'a>> + Clone,
    mut tested_candidate: impl FnMut(),
) -> Option<f64> {
    if default_ns > 0 {
        return Some(1e9 / default_ns as f64);
    }
    let count = packets.clone().count();
    if count < 3 || scale_ns == 0 {
        return None;
    }
    let first = packets.clone().next()?.timestamp;
    let delta = i128::from(packets.clone().nth(1)?.timestamp) - i128::from(first);
    if delta <= 0 {
        return None;
    }
    let mut uniform = true;
    let mut previous = first;
    for (i, packet) in packets.clone().enumerate() {
        if i > 0 && packet.timestamp <= previous {
            return None;
        }
        previous = packet.timestamp;
        uniform &= i128::from(packet.timestamp) - i128::from(first) == i as i128 * delta;
    }
    if uniform {
        if packets
            .clone()
            .any(|p| p.duration.is_some_and(|d| i128::from(d) != delta))
        {
            return None;
        }
        return Some(1e9 / delta.checked_mul(i128::from(scale_ns))? as f64);
    }

    let tick = i128::from(scale_ns);
    let span = (i128::from(previous) - i128::from(first)).checked_mul(tick)?;
    let mut windows = [(1, 1, 0, -1), (1000, 1001, 0, -1)];
    let mut candidates = 0;
    for (multiplier, denominator, lower, upper) in &mut windows {
        let period_numerator = 1_000_000_000 * *denominator;
        let elapsed = (count - 1) as i128 * period_numerator;
        // Endpoint residual must be strictly within one tick. These open
        // bounds enumerate every plausible N, not just the rounded mean.
        let lower_divisor = span.checked_add(tick)?.checked_mul(*multiplier)?;
        let upper_divisor = span.checked_sub(tick)?.checked_mul(*multiplier)?;
        // 1 <= N*multiplier/denominator <= MAX_PROBE_RATE, exactly.
        *lower = (elapsed / lower_divisor + 1).max((*denominator + *multiplier - 1) / *multiplier);
        *upper = ((elapsed - 1) / upper_divisor).min(MAX_PROBE_RATE * *denominator / *multiplier);
        candidates += (*upper - *lower + 1).max(0);
        if candidates > MAX_PROBE_CANDIDATES {
            return None;
        }
    }
    let mut matched = None;
    for (multiplier, denominator, lower, upper) in windows {
        let period_numerator = 1_000_000_000 * denominator;
        for n in lower..=upper {
            // 1001*k * 1000/1001 duplicates integer 1000*k, already tested.
            if denominator == 1001 && n % 1001 == 0 {
                continue;
            }
            tested_candidate();
            let numerator = n * multiplier;
            let quantum = tick.checked_mul(numerator)?;
            let (mut low, mut high) = (0, 0);
            let mut fits = true;
            for (i, packet) in packets.clone().enumerate() {
                let elapsed =
                    (i128::from(packet.timestamp) - i128::from(first)).checked_mul(quantum)?;
                let residual = elapsed.checked_sub(i as i128 * period_numerator)?;
                low = low.min(residual);
                high = high.max(residual);
                if high.checked_sub(low)? >= quantum {
                    fits = false;
                    break;
                }
                if let Some(duration) = packet.duration {
                    let residual = i128::from(duration).checked_mul(quantum)? - period_numerator;
                    if residual.checked_abs()? >= quantum {
                        fits = false;
                        break;
                    }
                }
            }
            if fits {
                if matched.is_some() {
                    return None;
                }
                matched = Some(numerator as f64 / denominator as f64);
            }
        }
    }
    matched
}

// Decode keeps its independent interval and duration/count ceiling.
pub fn video_duration(d: &TimingScan, t: &media_webm::Track<'_>) -> Result<Option<u64>> {
    if t.default_duration_ns > 0 {
        return Ok(Some(t.default_duration_ns));
    }
    let mut previous = None;
    for p in d.packets().iter().filter(|p| p.track == t.number) {
        if let Some(duration) = p.duration.filter(|n| *n > 0) {
            return Ok(Some(
                duration
                    .checked_mul(d.scale_ns)
                    .ok_or("TIMESTAMP_OVERFLOW")?,
            ));
        }
        if let Some(last) = previous
            && p.timestamp > last
        {
            let delta = p
                .timestamp
                .checked_sub(last)
                .ok_or("TIMESTAMP_OVERFLOW: packet delta")?;
            let delta = delta
                .checked_abs()
                .ok_or("TIMESTAMP_OVERFLOW: packet delta")? as u64;
            return Ok(Some(
                delta.checked_mul(d.scale_ns).ok_or("TIMESTAMP_OVERFLOW")?,
            ));
        }
        previous = Some(p.timestamp);
    }
    Ok(None)
}

