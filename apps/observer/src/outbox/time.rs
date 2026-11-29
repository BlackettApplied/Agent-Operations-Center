//! Timestamp and UUID helpers for the observer (zero external date/uuid crates).

use std::time::{SystemTime, UNIX_EPOCH};

use rand::rngs::OsRng;
use rand::RngCore;

/// Current UTC Unix timestamp in milliseconds.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// Current UTC timestamp formatted as RFC 3339 with millisecond precision (`YYYY-MM-DDTHH:MM:SS.sssZ`).
pub fn now_rfc3339_utc() -> String {
    ms_to_rfc3339_utc(now_ms())
}

/// Format an epoch-millisecond timestamp as fixed-width RFC 3339 UTC (`YYYY-MM-DDTHH:MM:SS.sssZ`).
///
/// Fixed-width UTC RFC 3339 strings sort lexicographically in chronological order.
pub fn ms_to_rfc3339_utc(ms: i64) -> String {
    let clamped = ms.max(0);
    let total_secs = clamped.div_euclid(1_000);
    let millis = clamped.rem_euclid(1_000);

    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Parse a UTC RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SS(.fff)?Z`) to epoch milliseconds.
pub fn rfc3339_to_ms(raw: &str) -> Option<i64> {
    let s = raw.trim().strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let num = |part: &str, len: usize| -> Option<i64> {
        (part.len() == len && part.bytes().all(|b| b.is_ascii_digit())).then(|| part.parse().ok())?
    };
    let d: Vec<&str> = date.split('-').collect();
    let (hms, frac) = match time.split_once('.') {
        Some((h, f)) if !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()) => (h, f),
        Some(_) => return None,
        None => (time, ""),
    };
    let t: Vec<&str> = hms.split(':').collect();
    if d.len() != 3 || t.len() != 3 {
        return None;
    }
    let (year, month, day) = (num(d[0], 4)?, num(d[1], 2)?, num(d[2], 2)?);
    let (h, m, sec) = (num(t[0], 2)?, num(t[1], 2)?, num(t[2], 2)?);
    if year < 1970 || !(1..=12).contains(&month) || !(1..=31).contains(&day) || h > 23 || m > 59 || sec > 59 {
        return None;
    }
    let ms: i64 = format!("{:0<3}", &frac[..frac.len().min(3)]).parse().ok()?;
    // Days from civil (Howard Hinnant).
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let out = ((days * 86_400 + h * 3_600 + m * 60 + sec) * 1_000) + ms;
    // Reject impossible dates (Feb 31 rolls into March).
    (ms_to_rfc3339_utc(out).get(..10) == Some(date)).then_some(out)
}

/// Howard Hinnant's algorithm converting days since 1970-01-01 to proleptic Gregorian `(Y, M, D)`.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

/// Generate a random RFC 9562 UUIDv7 string (48-bit ms timestamp + random bits).
pub fn new_uuid_v7() -> String {
    let ms = now_ms().max(0) as u64;

    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);

    bytes[0] = ((ms >> 40) & 0xff) as u8;
    bytes[1] = ((ms >> 32) & 0xff) as u8;
    bytes[2] = ((ms >> 24) & 0xff) as u8;
    bytes[3] = ((ms >> 16) & 0xff) as u8;
    bytes[4] = ((ms >> 8) & 0xff) as u8;
    bytes[5] = (ms & 0xff) as u8;

    // Version 7 (0b0111)
    bytes[6] = (bytes[6] & 0x0f) | 0x70;
    // Variant RFC 4122 (0b10)
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    format_uuid(&bytes)
}

/// Generate a random RFC 4122 UUIDv4 string.
pub fn new_uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format_uuid(&bytes)
}

fn format_uuid(b: &[u8; 16]) -> String {
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3],
        b[4], b[5],
        b[6], b[7],
        b[8], b[9],
        b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

#[cfg(test)]
mod rfc3339_parse_tests {
    use super::*;
    #[test]
    fn round_trips() {
        for ms in [0_i64, 1_795_900_000_123, 1_700_000_000_000] {
            assert_eq!(rfc3339_to_ms(&ms_to_rfc3339_utc(ms)), Some(ms));
        }
        assert_eq!(rfc3339_to_ms("2026-11-29T15:09:51Z"), rfc3339_to_ms("2026-11-29T15:09:51.000Z"));
        assert_eq!(rfc3339_to_ms("2026-11-29T15:09:51.5Z").map(|v| v % 1000), Some(500));
        assert_eq!(rfc3339_to_ms("2026-11-29 15:09"), None);
        assert_eq!(rfc3339_to_ms("2026-02-31T00:00:00Z"), None);
        assert_eq!(rfc3339_to_ms("2026-11-29T15:09:51.x1Z"), None);
        assert_eq!(rfc3339_to_ms("2026-11-29T15:09:51+00:00"), None);
        assert_eq!(rfc3339_to_ms("2026-11-29T15:09:51.Z"), None);
        assert_eq!(rfc3339_to_ms("2026-11-29T-1:09:51Z"), None);
        assert_eq!(rfc3339_to_ms("2026-11-29T15:09:51:07Z"), None);
    }
}
