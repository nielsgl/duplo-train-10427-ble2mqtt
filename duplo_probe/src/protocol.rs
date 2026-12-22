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

// LEGO Wireless Protocol 3, Hub Actions and Port Input Format Setup.
pub const SWITCH_OFF: [u8; 4] = [4, 0, 0x02, 0x01];
pub const WILL_SWITCH_OFF: [u8; 4] = [4, 0, 0x02, 0x30];
pub const SPEED_SUBSCRIBE: [u8; 10] = [10, 0, 0x41, 0x33, 0, 1, 0, 0, 0, 1];
pub const SPEED_REQUEST: [u8; 5] = [5, 0, 0x21, 0x33, 0];

pub fn frames(mut data: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        let size = *data.first()?;
        if !(3..128).contains(&size) {
            return None;
        }
        let (frame, remaining) = data.split_at_checked(size as usize)?;
        data = remaining;
        Some(frame)
    })
}

pub fn moving(frame: &[u8]) -> Option<bool> {
    match frame {
        [5, 0, 0x45, 0x33, v] => Some(*v != 0),
        [6, 0, 0x45, 0x33, lo, hi] => Some(*lo != 0 || *hi != 0),
        _ => None,
    }
}

const fn motor(power: i8) -> [u8; 8] {
    [8, 0, 0x81, 0x32, 0x11, 0x51, 0, power as u8]
}

/// A notification can contain several LWP messages. Only accept a complete
/// hub-property update (or the request opcode echoed by some firmware).
pub fn battery(data: &[u8]) -> Option<u8> {
    for frame in frames(data) {
        if let [6, 0, 1, 6, 5 | 6, level @ 0..=100] = frame {
            return Some(*level);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_and_shutdown_frames() {
        let buffer = [
            5, 0, 0x45, 0x33, 255, 6, 0, 0x45, 0x33, 0, 0, 4, 0, 2, 0x30, 127,
        ];
        let mut f = frames(&buffer);
        assert_eq!(moving(f.next().unwrap()), Some(true));
        assert_eq!(moving(f.next().unwrap()), Some(false));
        assert_eq!(f.next(), Some(WILL_SWITCH_OFF.as_slice()));
        assert!(f.next().is_none());
        assert_eq!(moving(&[5, 0, 0x45, 0x32, 12]), None);
        assert_eq!(SWITCH_OFF, [4, 0, 2, 1]);
        assert_eq!(SPEED_REQUEST, [5, 0, 0x21, 0x33, 0]);
    }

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
