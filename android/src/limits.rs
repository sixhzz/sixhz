//! The most that the volume of each output may be, which the listener chose to protect their ears.
//! Kept here for the threads that change a volume: the engine, the keys and the screens.

use crate::outs::Chosen;
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

/// By [`Chosen::key`], in percent.
pub type Limits = BTreeMap<String, u8>;

/// What can be chosen. 100 is no limit.
#[cfg_attr(windows, allow(dead_code))]
pub const CHOICES: [u8; 8] = [100, 90, 80, 70, 60, 50, 40, 30];

static LIMITS: Mutex<Limits> = Mutex::new(BTreeMap::new());

fn limits() -> MutexGuard<'static, Limits> {
    LIMITS.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn set(all: &Limits) {
    limits().clone_from(all);
}

/// The highest position of the volume for this output, 1.0 without a limit.
pub fn of(output: &Chosen) -> f32 {
    limits()
        .get(&output.key())
        .map_or(1.0, |&percent| part(percent))
}

/// Never silent, whatever a damaged file says.
fn part(percent: u8) -> f32 {
    f32::from(percent.clamp(1, 100)) / 100.0
}

#[cfg_attr(windows, allow(dead_code))]
pub fn label(percent: u8) -> String {
    match percent {
        100.. => "Sem limite".into(),
        less => format!("Até {less}%"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_output_has_its_own_limit_wherever_it_is_plugged_in() {
        let out = |kind: &str, name: &str| Chosen {
            kind: kind.into(),
            name: name.into(),
        };
        let all = [
            (out("bluetooth", "Fone A").key(), 60),
            (out("wired", "SM-S911B").key(), 50),
            (Chosen::dac("usb:1234:5678").key(), 0),
        ];
        set(&all.into());
        assert_eq!(of(&out("bluetooth", "Fone A")), 0.6);
        assert_eq!(of(&out("bluetooth", "Fone B")), 1.0);
        // Android names the jack after the phone, and not always in the same way.
        assert_eq!(of(&out("wired", "outro nome")), 0.5);
        assert_eq!(of(&out("speaker", "SM-S911B")), 1.0);
        assert_eq!(of(&Chosen::dac("usb:1234:5678")), 0.01);
        set(&Limits::new());
        assert_eq!(of(&out("wired", "")), 1.0);
    }
}
