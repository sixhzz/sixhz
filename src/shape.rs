//! What the listener chooses for the last steps of the sound: how a rate is changed, how bits are
//! left out, what low volumes gain, and where the speakers are. All of it belongs to the advanced
//! mode, and none of it acts until it is chosen.

use crate::resample::Cut;
use crate::speakers::Speakers;
use serde::{Deserialize, Serialize};

/// The noise that replaces the error of rounding to fewer bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Dither {
    /// Even over all frequencies, and as loud whatever the music does.
    #[default]
    Tpdf,
    /// The same noise moved up, where it is heard less.
    High,
    /// For 16 bits: the error goes where the ear hears least.
    Shaped,
    /// Only rounded.
    None,
}

impl Dither {
    pub const ALL: [(Dither, &str, &str); 4] = [
        (
            Dither::Tpdf,
            "TPDF",
            "O padrão: um chiado muito baixo e constante no lugar da distorção",
        ),
        (
            Dither::High,
            "TPDF agudo",
            "O mesmo chiado empurrado para o agudo, onde se ouve menos",
        ),
        (
            Dither::Shaped,
            "Noise shaping",
            "Em 16 bits, leva o erro para onde o ouvido é menos sensível. Em 24 bits fica o TPDF",
        ),
        (
            Dither::None,
            "Sem dither",
            "Só arredonda. Trechos muito baixos podem distorcer",
        ),
    ];

    pub fn name(self) -> &'static str {
        Dither::ALL[self as usize].1
    }

    /// What is used for this many bits. With 24 there is nothing left to move out of the way.
    pub fn on(self, bits: u32) -> Dither {
        match self {
            Dither::Shaped if bits > 16 => Dither::Tpdf,
            other => other,
        }
    }
}

/// More bass and treble when the volume is low, as the ear needs.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Loudness {
    pub on: bool,
    /// The volume, in percent, where the music sounds right without any help.
    pub from: u8,
}

impl Default for Loudness {
    fn default() -> Self {
        Loudness {
            on: false,
            from: 100,
        }
    }
}

impl Loudness {
    /// The most that the bass and the treble gain, in decibels. Below what the volume takes away,
    /// so the sum never gets louder than the file.
    pub const MOST: [f32; 2] = [10.0, 3.0];
    /// What they gain for each decibel that the volume takes away, close to the curves of
    /// ISO 226.
    const PART: [f32; 2] = [0.3, 0.08];

    /// What the bass and the treble gain at this position of the volume.
    pub fn gains(self, volume: f32) -> [f32; 2] {
        if !self.on || volume <= 0.0 {
            return [0.0; 2];
        }
        // The position is the cube root of the gain.
        let from = f32::from(self.from.clamp(1, 100)) / 100.0;
        let down = (60.0 * (from / volume).log10()).max(0.0);
        [0, 1].map(|i| (down * Loudness::PART[i]).min(Loudness::MOST[i]))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Shaping {
    pub cut: Cut,
    pub dither: Dither,
    pub loudness: Loudness,
    /// Only on the PC.
    pub speakers: Speakers,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_low_volume_gains_bass_and_never_more_than_it_took_away() {
        for (i, (dither, name, _)) in Dither::ALL.into_iter().enumerate() {
            assert_eq!((dither as usize, dither.name()), (i, name));
        }
        let mut l = Loudness::default();
        assert_eq!(l.gains(0.2), [0.0; 2], "it acts though it is off");
        l.on = true;
        assert_eq!(l.gains(1.0), [0.0; 2]);
        assert_eq!(l.gains(0.0), [0.0; 2]);
        let mut last = 0.0;
        for percent in (1..100).rev() {
            let volume = percent as f32 / 100.0;
            let [bass, treble] = l.gains(volume);
            let down = -60.0 * volume.log10();
            assert!(bass >= last && bass <= Loudness::MOST[0] && bass < down);
            assert!(treble <= bass);
            last = bass;
        }
        assert_eq!(last, Loudness::MOST[0]);
        // Up to the volume that sounds right it does nothing.
        l.from = 50;
        assert_eq!(l.gains(0.8), [0.0; 2]);
        assert!(l.gains(0.3)[0] > 3.0);
        // A damaged file.
        l.from = 0;
        assert!(l.gains(0.5)[0].is_finite());
    }
}
