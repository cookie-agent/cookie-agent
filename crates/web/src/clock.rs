//! The daemon's clock, as the page reads it (docs/site/specs/server-clock.md):
//! the browser's clock corrected by the offset the last handshake measured,
//! so relative times and timers agree with the times the daemon stamps on
//! events even when the device's own clock is off.

use std::cell::Cell;

thread_local! {
    /// How far the daemon's clock is ahead of the browser's, in
    /// milliseconds; 0 until a handshake measured it.
    static OFFSET_MS: Cell<f64> = const { Cell::new(0.0) };
}

/// The offset `server_time` gives, for a handshake sent at `sent_ms` and
/// answered at `received_ms` by the browser's clock: the daemon's clock
/// read at the midpoint of the two.
pub fn offset_ms(server_time: jiff::Timestamp, sent_ms: f64, received_ms: f64) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let server = server_time.as_millisecond() as f64;
    server - (sent_ms + received_ms) / 2.0
}

/// Keeps the offset a handshake measured; none from a daemon that sends no
/// time leaves the clock uncorrected.
pub fn set_offset(offset: Option<f64>) {
    OFFSET_MS.with(|cell| cell.set(offset.filter(|offset| offset.is_finite()).unwrap_or(0.0)));
}

/// The browser's clock, in milliseconds; the system's in native tests.
#[cfg(target_arch = "wasm32")]
fn browser_ms() -> f64 {
    js_sys::Date::now()
}

#[cfg(not(target_arch = "wasm32"))]
fn browser_ms() -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let now = jiff::Timestamp::now().as_millisecond() as f64;
    now
}

/// Now by the daemon's clock.
pub fn now() -> jiff::Timestamp {
    let corrected = browser_ms() + OFFSET_MS.with(Cell::get);
    #[allow(clippy::cast_possible_truncation)]
    jiff::Timestamp::from_millisecond(corrected.round() as i64)
        .unwrap_or_else(|_| jiff::Timestamp::now())
}

#[cfg(test)]
mod tests {
    use super::offset_ms;

    #[test]
    fn the_offset_reads_the_daemon_at_the_round_trip_s_midpoint() {
        let server = jiff::Timestamp::from_millisecond(1_000_000).unwrap();
        // A browser 115 s ahead, with a 200 ms round trip.
        let sent = 1_000_000.0 + 115_000.0 - 100.0;
        assert!((offset_ms(server, sent, sent + 200.0) + 115_000.0).abs() < 1e-6);
        // In step: no offset.
        assert!(offset_ms(server, 999_900.0, 1_000_100.0).abs() < 1e-6);
    }
}
