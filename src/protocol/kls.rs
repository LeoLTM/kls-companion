//! Kelly KLS serial protocol: framing, command codes and telemetry decoding.
//!
//! Frame: `[cmd, len, data[len], checksum]`, `len <= 16`, checksum = sum of all previous
//! bytes modulo 256. Replies use the same format and repeat the command code.

pub const MAX_DATA: usize = 16;

/// Command codes.
pub mod cmd {
    /// Protocol/code version; used as connection handshake.
    pub const HANDSHAKE: u8 = 0x11;
    pub const MONITOR_1: u8 = 0x3A;
    pub const MONITOR_2: u8 = 0x3B;
    pub const IMAGE_OPEN: u8 = 0xF1;
    /// Data: `[addr_lo, count, addr_hi]`, reply: `count` bytes.
    pub const IMAGE_READ: u8 = 0xF2;
    /// Data: `[addr_lo, count, addr_hi, bytes...]`.
    pub const IMAGE_WRITE: u8 = 0xF3;
    /// Burn the written data to flash.
    pub const IMAGE_BURN: u8 = 0xF4;
}

pub fn checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |sum, b| sum.wrapping_add(*b))
}

pub fn encode_frame(cmd: u8, data: &[u8]) -> Vec<u8> {
    debug_assert!(data.len() <= MAX_DATA);
    let mut frame = Vec::with_capacity(data.len() + 3);
    frame.push(cmd);
    frame.push(data.len() as u8);
    frame.extend_from_slice(data);
    frame.push(checksum(&frame));
    frame
}

/// Find a valid reply to `cmd` in `buf`, skipping leading garbage and unrelated bytes.
/// Returns the complete frame, or `None` if more bytes are needed.
pub fn find_reply(buf: &[u8], cmd: u8, expected_len: Option<usize>) -> Option<&[u8]> {
    (0..buf.len()).find_map(|start| {
        let frame = &buf[start..];
        if frame[0] != cmd {
            return None;
        }
        let len = *frame.get(1)? as usize;
        if len > MAX_DATA || expected_len.is_some_and(|e| e != len) {
            return None;
        }
        let frame = frame.get(..len + 3)?;
        (checksum(&frame[..len + 2]) == frame[len + 2]).then_some(frame)
    })
}

/// Fault bits of the monitor's error status word.
const FAULTS: [(u16, &str); 13] = [
    (0, "Identification error"),
    (1, "Over voltage"),
    (2, "Low voltage"),
    (4, "Motor locked / stall"),
    (5, "Internal supply (V+) error"),
    (6, "Controller over temperature"),
    (7, "High pedal"),
    (9, "Reset error"),
    (10, "Pedal error"),
    (11, "Hall sensor error"),
    (13, "Emergency reverse error"),
    (14, "Motor over temperature"),
    (15, "Current meter error"),
];

#[derive(Debug, Clone, PartialEq, Default)]
pub struct KlsTelemetry {
    pub throttle: u8,
    pub brake_pedal: u8,
    pub brake_switch: bool,
    pub foot_switch: bool,
    pub forward_switch: bool,
    pub reverse: bool,
    pub hall_a: bool,
    pub hall_b: bool,
    pub hall_c: bool,
    pub battery_voltage_v: u8,
    pub motor_temp_c: u8,
    pub controller_temp_c: u8,
    pub setting_reverse: bool,
    pub actual_reverse: bool,
    pub brake_switch_2: bool,
    pub low_speed: bool,
    pub faults: u16,
    pub rpm: u16,
    pub phase_current_a: u16,
}

impl KlsTelemetry {
    /// Payload of a MONITOR_1 reply.
    pub fn update_monitor1(&mut self, d: &[u8; MAX_DATA]) {
        self.throttle = d[0];
        self.brake_pedal = d[1];
        self.brake_switch = d[2] != 0;
        self.foot_switch = d[3] != 0;
        self.forward_switch = d[4] != 0;
        self.reverse = d[5] != 0;
        self.hall_a = d[6] != 0;
        self.hall_b = d[7] != 0;
        self.hall_c = d[8] != 0;
        self.battery_voltage_v = d[9];
        self.motor_temp_c = d[10];
        self.controller_temp_c = d[11];
        self.setting_reverse = d[12] != 0;
        self.actual_reverse = d[13] != 0;
        self.brake_switch_2 = d[14] != 0;
        self.low_speed = d[15] != 0;
    }

    /// Payload of a MONITOR_2 reply. All values are unscaled.
    pub fn update_monitor2(&mut self, d: &[u8; MAX_DATA]) {
        self.faults = u16::from_be_bytes([d[0], d[1]]);
        self.rpm = u16::from_be_bytes([d[2], d[3]]);
        self.phase_current_a = u16::from_be_bytes([d[4], d[5]]);
    }

    pub fn fault_names(&self) -> Vec<&'static str> {
        FAULTS
            .iter()
            .filter(|(bit, _)| self.faults & (1 << bit) != 0)
            .map(|(_, name)| *name)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_known_frames() {
        assert_eq!(encode_frame(cmd::IMAGE_OPEN, &[]), [0xF1, 0x00, 0xF1]);
        assert_eq!(
            encode_frame(cmd::IMAGE_READ, &[0x50, 0x10, 0x01]),
            [0xF2, 0x03, 0x50, 0x10, 0x01, 0x56]
        );
        assert_eq!(encode_frame(cmd::MONITOR_1, &[]), [0x3A, 0x00, 0x3A]);
    }

    #[test]
    fn reply_search_resyncs() {
        let reply = encode_frame(0xF2, &[0xF2; 16]);
        let mut buf = vec![0x00, 0xF2, 0x03]; // garbage, including a fake header
        buf.extend(&reply);
        assert_eq!(find_reply(&buf, 0xF2, Some(16)), Some(&reply[..]));
        // Incomplete, corrupt, or an echo of the request: no reply.
        assert_eq!(find_reply(&reply[..18], 0xF2, Some(16)), None);
        let mut bad = reply.clone();
        bad[5] ^= 1;
        assert_eq!(find_reply(&bad, 0xF2, Some(16)), None);
        assert_eq!(find_reply(&[0x3A, 0x00, 0x3A], 0x3A, Some(16)), None);
    }

    #[test]
    fn decodes_telemetry() {
        let mut t = KlsTelemetry::default();
        t.update_monitor1(&[128, 7, 0, 1, 1, 0, 1, 0, 1, 72, 35, 42, 0, 1, 0, 1]);
        assert_eq!((t.throttle, t.brake_pedal), (128, 7));
        assert_eq!(t.battery_voltage_v, 72);
        assert_eq!((t.motor_temp_c, t.controller_temp_c), (35, 42));
        assert!(t.foot_switch && t.forward_switch && !t.reverse);
        assert!(t.hall_a && !t.hall_b && t.hall_c);
        assert!(t.actual_reverse && !t.setting_reverse && t.low_speed);

        let mut d = [0u8; 16];
        d[..6].copy_from_slice(&[0x08, 0x04, 0x0F, 0xA0, 0x00, 0x96]);
        t.update_monitor2(&d);
        assert_eq!((t.rpm, t.phase_current_a), (4000, 150));
        assert_eq!(t.fault_names(), ["Low voltage", "Hall sensor error"]);
    }
}
