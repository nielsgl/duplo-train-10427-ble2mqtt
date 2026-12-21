//! The app's Docker context is self-contained. Keep this allowlist in sync
//! with the main bridge via the parity test in src/protocol.rs.
use uuid::{Uuid, uuid};

pub const SERVICE: Uuid = uuid!("00001623-1212-efde-1623-785feabcd123");
pub const CHARACTERISTIC: Uuid = uuid!("00001624-1212-efde-1623-785feabcd123");
pub const LEGO: u16 = 0x0397;
pub const BATTERY: [u8; 5] = [5, 0, 1, 6, 5];
pub const GREEN: [u8; 11] = [11, 0, 0x81, 0x34, 0x11, 0x51, 1, 4, 1, 7, 0];

pub const HORN: [u8; 11] = [11, 0, 0x81, 0x34, 0x11, 0x51, 1, 7, 1, 0, 0];
pub const FORWARD: [u8; 8] = motor(40);
pub const BACKWARD: [u8; 8] = motor(-40);
pub const STOP: [u8; 8] = motor(0);

const fn motor(power: i8) -> [u8; 8] {
    [8, 0, 0x81, 0x32, 0x11, 0x51, 0, power as u8]
}

/// A notification can contain several LWP messages. Only accept a complete
/// hub-property update (or the request opcode echoed by some firmware).
pub fn battery(mut data: &[u8]) -> Option<u8> {
    while let Some(&size) = data.first() {
        if size < 3 || size & 0x80 != 0 {
            return None;
        }
        let (frame, remaining) = data.split_at_checked(size as usize)?;
        if let [6, 0, 1, 6, 5 | 6, level @ 0..=100] = frame {
            return Some(*level);
        }
        data = remaining;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_credible_battery_values() {
        assert_eq!(battery(&[3, 0, 4, 6, 0, 1, 6, 6, 85]), Some(85));
        assert_eq!(battery(&[6, 0, 1, 6, 5, 0]), Some(0));
        for data in [
            &BATTERY[..],
            &[0],
            &[6, 0, 1, 6, 6],
            &[6, 0, 1, 6, 6, 101],
            &[6, 0, 1, 7, 6, 50],
        ] {
            assert_eq!(battery(data), None);
        }
    }
}
