//! Is the PC clock good enough for FT8? Two independent checks: ask an NTP
//! server, and look at the timing of the stations being decoded.

use std::net::UdpSocket;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::Result;

/// Warn past this NTP offset, seconds.
const NTP_LIMIT: f64 = 0.5;
/// Warn past this median DT, seconds. Looser: it includes radio and audio latency.
const DT_LIMIT: f64 = 1.0;
/// Seconds from the NTP epoch (1900) to the Unix epoch.
const NTP_EPOCH: f64 = 2_208_988_800.0;

/// Server time minus PC time, seconds: positive means the PC is slow.
pub fn ntp_offset(server: &str) -> Result<f64> {
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    socket.set_read_timeout(Some(Duration::from_secs(3)))?;
    socket.connect((server, 123))?;
    let mut packet = [0u8; 48];
    packet[0] = 0x23; // version 4, client
    let now = || SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    let sent = now();
    socket.send(&packet)?;
    let n = socket.recv(&mut packet)?;
    let received = now();
    offset_from_reply(&packet[..n], sent, received).ok_or_else(|| "bad NTP reply".into())
}

fn offset_from_reply(reply: &[u8], sent: f64, received: f64) -> Option<f64> {
    // Server mode, and a stratum that means it is synchronised.
    if reply.len() < 48 || reply[0] & 7 != 4 || !(1..16).contains(&reply[1]) {
        return None;
    }
    let stamp = |at: usize| -> Option<f64> {
        let secs = u32::from_be_bytes(reply[at..at + 4].try_into().ok()?);
        let frac = u32::from_be_bytes(reply[at + 4..at + 8].try_into().ok()?);
        Some(secs as f64 + frac as f64 / 4_294_967_296.0 - NTP_EPOCH)
    };
    let (server_in, server_out) = (stamp(32)?, stamp(40)?);
    Some(((server_in - sent) + (server_out - received)) / 2.0)
}

pub fn median(mut values: Vec<f32>) -> Option<f32> {
    values.sort_by(f32::total_cmp);
    values.get(values.len() / 2).copied()
}

/// The warning to show, if any. `dt` is the median over recent decodes.
pub fn warning(ntp: Option<f64>, dt: Option<f32>) -> Option<String> {
    if let Some(offset) = ntp.filter(|o| o.abs() > NTP_LIMIT) {
        let way = if offset > 0.0 { "slow" } else { "fast" };
        return Some(format!("PC clock is {:.1} s {way}. Sync Windows time before operating.", offset.abs()));
    }
    let dt = dt.filter(|d| f64::from(d.abs()) > DT_LIMIT)?;
    Some(format!("Stations are arriving {dt:+.1} s off the slot. Check the PC clock."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_offset_from_a_reply() {
        let mut reply = [0u8; 48];
        reply[0] = 0x24;
        reply[1] = 2;
        let secs = (NTP_EPOCH as u64 + 1002) as u32;
        reply[32..36].copy_from_slice(&secs.to_be_bytes());
        reply[40..44].copy_from_slice(&secs.to_be_bytes());
        assert_eq!(offset_from_reply(&reply, 999.0, 1001.0), Some(2.0));
        reply[1] = 0;
        assert_eq!(offset_from_reply(&reply, 999.0, 1001.0), None);
    }

    #[test]
    fn warns_only_past_the_limits() {
        assert_eq!(warning(Some(-0.33), Some(0.4)), None);
        assert!(warning(Some(-0.8), None).is_some_and(|w| w.contains("fast")));
        assert!(warning(None, Some(1.4)).is_some());
        assert_eq!(warning(None, None), None);
    }
}
