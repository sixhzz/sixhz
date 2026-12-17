//! Where the sound can go: the outputs of Android, the DACs driven directly and, when paired, the
//! PC. Android gives an output another number each time it is plugged in, so the choice is kept as
//! its kind and name, and found again in the list of now.
//!
//! Plain Rust, without Android, so that the Windows tests build it too.

use crate::output::{Aim, DeviceInfo, RATES, khz};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// The ids of the outputs of Android for the player start with this, then their number.
pub const PREFIX: &str = "out:";

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Kind {
    Speaker,
    Wired,
    Bluetooth,
    Usb,
    Hdmi,
    Line,
}

impl Kind {
    /// From the types of `android.media.AudioDeviceInfo`. None for what music does not go to: the
    /// earpiece, the calls (Bluetooth SCO is for them too), and the inside of Android.
    fn of(kind: i32) -> Option<Kind> {
        match kind {
            2 => Some(Kind::Speaker),
            3 | 4 => Some(Kind::Wired),
            8 | 23 | 26 | 27 | 30 => Some(Kind::Bluetooth),
            11 | 12 | 22 => Some(Kind::Usb),
            9 | 10 | 29 => Some(Kind::Hdmi),
            5 | 6 | 13 | 19 | 31 => Some(Kind::Line),
            _ => None,
        }
    }

    /// How the choice is saved.
    fn word(self) -> &'static str {
        match self {
            Kind::Speaker => "speaker",
            Kind::Wired => "wired",
            Kind::Bluetooth => "bluetooth",
            Kind::Usb => "usb",
            Kind::Hdmi => "hdmi",
            Kind::Line => "line",
        }
    }

    /// Android names these after the phone, not after what is plugged in: the kind is enough.
    fn nameless(self) -> bool {
        matches!(self, Kind::Speaker | Kind::Wired | Kind::Line)
    }
}

/// One output of Android.
#[derive(Clone, PartialEq, Debug)]
pub struct Out {
    /// `AudioDeviceInfo.getId()`.
    pub id: i32,
    pub kind: Kind,
    pub name: String,
    /// The rates Android says the device takes; empty when it does not say.
    pub rates: Vec<u32>,
    /// Bluetooth LE Audio, which has a codec of its own.
    pub low_energy: bool,
}

impl Out {
    pub fn label(&self) -> String {
        let named = |otherwise: &str| match self.name.as_str() {
            "" => otherwise.to_string(),
            name => name.to_string(),
        };
        match self.kind {
            Kind::Speaker => "Alto-falante".into(),
            Kind::Wired => "Fone com fio".into(),
            Kind::Bluetooth => named("Bluetooth"),
            Kind::Usb => named("USB"),
            Kind::Hdmi => "HDMI".into(),
            Kind::Line => "Saída de linha".into(),
        }
    }

    pub fn about(&self) -> &'static str {
        match self.kind {
            Kind::Speaker => "Do celular",
            Kind::Wired => "Ligado ao celular",
            Kind::Bluetooth => "Bluetooth",
            Kind::Usb => "USB, através do Android",
            Kind::Hdmi => "Tela ou receiver",
            Kind::Line => "Ligada ao celular",
        }
    }

    pub fn engine_id(&self) -> String {
        format!("{PREFIX}{}", self.id)
    }

    pub fn chosen(&self) -> Chosen {
        Chosen {
            kind: self.kind.word().into(),
            name: self.name.clone(),
        }
    }
}

/// Reads the list of `Outputs.java`: a line for each output with its number, type, rates and name,
/// with tabs between. Sorted by kind, and what Android lists twice only once.
pub fn read(list: &str) -> Vec<Out> {
    let mut all: Vec<Out> = Vec::new();
    for line in list.lines() {
        let mut parts = line.splitn(4, '\t');
        let mut next = || parts.next().unwrap_or_default();
        let (id, kind, rates, name) = (next(), next(), next(), next());
        let low_energy = matches!(kind, "26" | "27" | "30");
        let (Ok(id), Some(kind)) = (id.parse(), kind.parse().ok().and_then(Kind::of)) else {
            continue;
        };
        let mut rates: Vec<u32> = rates.split(',').filter_map(|r| r.parse().ok()).collect();
        rates.sort_unstable();
        let out = Out {
            id,
            kind,
            name: name.trim().to_string(),
            rates,
            low_energy,
        };
        let twin = |o: &Out| o.kind == kind && (kind.nameless() || o.name == out.name);
        if !all.iter().any(twin) {
            all.push(out);
        }
    }
    all.sort_by_key(|o| o.kind);
    all
}

/// The output the listener chose, as it is saved. Without a kind it is where Android sends the
/// sound.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Chosen {
    /// A [`Kind::word`], or `direct` for a DAC without Android.
    pub kind: String,
    /// The name Android gives it, or the id of the DAC.
    pub name: String,
}

const DIRECT_KIND: &str = "direct";

impl Chosen {
    /// The DAC `id`, played to without Android.
    pub fn dac(id: &str) -> Chosen {
        Chosen {
            kind: DIRECT_KIND.into(),
            name: id.into(),
        }
    }

    /// A name for what is remembered of this output, the same each time it is plugged in.
    pub fn key(&self) -> String {
        let nameless = [Kind::Speaker, Kind::Wired, Kind::Line];
        match nameless.iter().any(|k| k.word() == self.kind) {
            true => self.kind.clone(),
            false => format!("{}:{}", self.kind, self.name),
        }
    }

    pub fn is_automatic(&self) -> bool {
        self.kind.is_empty()
    }

    /// The id of the DAC to drive directly, if that was chosen.
    pub fn direct(&self) -> Option<&str> {
        (self.kind == DIRECT_KIND).then_some(self.name.as_str())
    }

    /// What was chosen among what is there now.
    pub fn find<'a>(&self, outs: &'a [Out]) -> Option<&'a Out> {
        (outs.iter())
            .find(|o| o.kind.word() == self.kind && (o.kind.nameless() || o.name == self.name))
    }

    /// The id for the player: `Some(None)` for where Android sends the sound, and None while what
    /// was chosen is not there.
    pub fn engine_id(&self, outs: &[Out], dacs: &[DeviceInfo]) -> Option<Option<String>> {
        if self.is_automatic() {
            return Some(None);
        }
        match self.direct() {
            Some(id) => dacs.iter().any(|d| d.id == id).then(|| Some(id.into())),
            None => self.find(outs).map(|o| Some(o.engine_id())),
        }
    }

    pub fn label(&self, dacs: &[DeviceInfo]) -> String {
        if let Some(id) = self.direct() {
            let dac = dacs.iter().find(|d| d.id == id);
            return dac.map_or_else(|| "DAC USB".into(), |d| d.name.clone());
        }
        match self.kind.as_str() {
            "" => "Automático".into(),
            "speaker" => "Alto-falante".into(),
            "wired" => "Fone com fio".into(),
            "line" => "Saída de linha".into(),
            "hdmi" => "HDMI".into(),
            _ => self.name.clone(),
        }
    }
}

/// One line of the list of outputs, except the PC.
#[derive(Clone, PartialEq, Debug)]
pub struct Line {
    pub chosen: Chosen,
    pub name: String,
    pub about: String,
}

/// What can be chosen now. The choice is in the list even while it is not plugged in.
pub fn lines(outs: &[Out], dacs: &[DeviceInfo], chosen: &Chosen) -> Vec<Line> {
    let mut all = vec![Line {
        chosen: Chosen::default(),
        name: "Automático".into(),
        about: "Onde o Android tocar".into(),
    }];
    all.extend(outs.iter().map(|o| Line {
        chosen: o.chosen(),
        name: o.label(),
        about: o.about().into(),
    }));
    all.extend(dacs.iter().map(|d| Line {
        chosen: Chosen::dac(&d.id),
        name: format!("{} (direto, sem o Android)", d.name),
        about: "DAC USB, com a taxa do arquivo".into(),
    }));
    if !all.iter().any(|l| same(&l.chosen, chosen)) {
        all.push(Line {
            name: chosen.label(dacs),
            chosen: chosen.clone(),
            about: "Não está conectado agora".into(),
        });
    }
    all
}

/// The same choice, also for a jack that Android names in another way after an update.
pub fn same(a: &Chosen, b: &Chosen) -> bool {
    let nameless = [Kind::Speaker, Kind::Wired, Kind::Line];
    a == b || (a.kind == b.kind && nameless.iter().any(|k| k.word() == a.kind))
}

/// Where Android really sends the sound, from the number its stream gives. None when it does not
/// say.
pub fn real(outs: &[Out], routed: i32) -> Option<&Out> {
    outs.iter().find(|o| o.id == routed)
}

/// Notices an output that Android opens when asked and then takes away at once, time after time.
/// Without this the player would give up, though the sound can go somewhere else.
#[derive(Clone, Copy, Default, Debug)]
pub struct Drops {
    output: i32,
    times: u32,
}

impl Drops {
    const AT_ONCE: Duration = Duration::from_secs(3);
    const MOST: u32 = 2;

    /// The stream to `output` was lost `after` it opened.
    pub fn lost(&mut self, output: i32, after: Duration) {
        if self.output != output || after > Drops::AT_ONCE {
            *self = Drops { output, times: 0 };
        }
        if after <= Drops::AT_ONCE {
            self.times += 1;
        }
    }

    /// True when `output` was lost too often. After that it gets one chance at a time.
    pub fn refuses(&mut self, output: i32) -> bool {
        let refused = self.output == output && self.times >= Drops::MOST;
        if refused {
            self.times = Drops::MOST - 1;
        }
        refused
    }
}

/// The rate the player hands the sound over at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Rate {
    /// The file's own.
    #[default]
    Auto,
    /// The one of the mixer of Android, which then has nothing to resample.
    Android,
    Fixed(u32),
    /// The file's own, doubled up to this one. Only for a DAC without Android, whose mixer would
    /// bring it back.
    Up(u32),
}

impl Rate {
    /// For the player. `mixer` is the rate of the mixer of Android when it is known; a DAC without
    /// Android has none.
    pub fn aim(self, mixer: Option<u32>, direct: bool) -> Aim {
        match self {
            Rate::Auto => Aim::Own,
            Rate::Android if direct => Aim::Own,
            Rate::Android => mixer.into(),
            Rate::Fixed(hz) => Aim::Fixed(hz),
            Rate::Up(most) if direct => Aim::Up(most),
            Rate::Up(_) => Aim::Own,
        }
    }

    pub fn label(self, mixer: Option<u32>) -> String {
        match (self, mixer) {
            (Rate::Auto, _) => "Automática".into(),
            (Rate::Android, Some(hz)) => format!("Igual ao Android ({} kHz)", khz(hz)),
            (Rate::Android, None) => "Igual ao Android".into(),
            (Rate::Fixed(hz), _) => format!("{} kHz", khz(hz)),
            (Rate::Up(most), _) => format!("Upsampling até {} kHz", khz(most)),
        }
    }
}

/// The rates to choose from. `direct` are those of the DAC driven without Android, which are known
/// only once it has played.
pub fn rates(direct: Option<&[u32]>) -> Vec<Rate> {
    let mut all = vec![Rate::Auto];
    let fixed = match direct {
        None => {
            all.push(Rate::Android);
            &RATES[..]
        }
        Some(own) => own,
    };
    all.extend(fixed.iter().map(|&hz| Rate::Fixed(hz)));
    all
}

/// What becomes of the rate after the player, for someone who wants to know: the mixer of Android
/// may change it again, and the device may take other rates than the mixer's.
pub fn after(handed: u32, mixer: Option<u32>, out: Option<&Out>) -> String {
    let mut text = match mixer {
        Some(m) if m == handed => format!(
            "O sixhz entrega {0} kHz, a mesma taxa do mixer do Android: ele não precisa reamostrar.",
            khz(m)
        ),
        Some(m) => format!(
            "O sixhz entrega {} kHz e o mixer do Android costuma trabalhar em {} kHz: nesse caso \
             ele reamostra depois.",
            khz(handed),
            khz(m)
        ),
        None => format!(
            "O sixhz entrega {} kHz. O Android não informou a taxa do mixer dele.",
            khz(handed)
        ),
    };
    if let Some(out) = out.filter(|o| !o.rates.is_empty()) {
        let rates: Vec<String> = out.rates.iter().map(|&r| khz(r)).collect();
        text += &format!(" {} aceita {} kHz.", out.label(), rates.join(", "));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "1\t1\t48000\tSM-S911B\n\
        2\t2\t48000\tSM-S911B\n\
        3\t18\t\tSM-S911B\n\
        29\t8\t44100,48000\tWH-1000XM5\n\
        30\t7\t16000\tWH-1000XM5\n\
        41\t22\t96000,44100\tUSB-Audio - FiiO K3\n\
        42\t11\t96000,44100\tUSB-Audio - FiiO K3\n\
        50\t25\t\tr_submix\n\
        lixo\n\n";

    #[test]
    fn only_outputs_for_music_are_listed_and_each_once() {
        let outs = read(LIST);
        let names: Vec<(i32, String)> = outs.iter().map(|o| (o.id, o.label())).collect();
        assert_eq!(
            names,
            [
                (2, "Alto-falante".to_string()),
                (29, "WH-1000XM5".into()),
                (41, "USB-Audio - FiiO K3".into()),
            ]
        );
        assert_eq!(outs[2].rates, [44_100, 96_000]);
        assert_eq!(read(""), []);
    }

    #[test]
    fn a_choice_is_found_again_under_another_number() {
        let outs = read(LIST);
        let chosen = outs[1].chosen();
        let text = serde_json::to_string(&chosen).unwrap();
        let chosen: Chosen = serde_json::from_str(&text).unwrap();
        assert_eq!(chosen.engine_id(&outs, &[]), Some(Some("out:29".into())));
        let later = read("2\t2\t\tx\n77\t8\t\tWH-1000XM5\n78\t8\t\tOutro fone\n");
        assert_eq!(chosen.engine_id(&later, &[]), Some(Some("out:77".into())));
        // Another headphone does not take its place, and neither does the speaker.
        let gone = read("2\t2\t\tx\n78\t8\t\tOutro fone\n");
        assert_eq!(chosen.engine_id(&gone, &[]), None);
        let shown = lines(&gone, &[], &chosen);
        assert_eq!(shown.last().unwrap().about, "Não está conectado agora");
        assert_eq!(shown.last().unwrap().name, "WH-1000XM5");
        // Any plug in the jack is the wired headphone.
        let wired = read("5\t3\t\tSM-A\n")[0].chosen();
        let other = read("9\t4\t\tSM-B\n");
        assert_eq!(wired.engine_id(&other, &[]), Some(Some("out:9".into())));
        assert_eq!(lines(&other, &[], &wired).len(), 2);
    }

    #[test]
    fn a_dac_is_listed_both_ways_and_automatic_is_the_start() {
        let dac = DeviceInfo {
            id: "usb:2972:0047".into(),
            name: "FiiO K3".into(),
        };
        let dacs = [dac];
        let all = lines(&read(LIST), &dacs, &Chosen::default());
        assert!(all[0].chosen.is_automatic());
        assert_eq!(all[0].chosen.engine_id(&[], &[]), Some(None));
        let direct = all.last().unwrap();
        assert_eq!(direct.name, "FiiO K3 (direto, sem o Android)");
        assert_eq!(direct.chosen.direct(), Some("usb:2972:0047"));
        let id = direct.chosen.engine_id(&[], &dacs);
        assert_eq!(id, Some(Some("usb:2972:0047".into())));
        assert_eq!(direct.chosen.engine_id(&[], &[]), None);
        // Settings of a version that knows more kinds of output do no harm.
        let strange: Chosen = serde_json::from_str(r#"{"kind":"holograma","x":1}"#).unwrap();
        assert_eq!(strange.engine_id(&read(LIST), &dacs), None);
    }

    #[test]
    fn the_real_output_is_the_one_android_says() {
        let outs = read(LIST);
        assert_eq!(real(&outs, 29).unwrap().label(), "WH-1000XM5");
        assert_eq!(real(&outs, 0), None);
    }

    #[test]
    fn an_output_lost_at_once_twice_is_left_alone_for_now() {
        let (soon, late) = (Duration::from_millis(200), Duration::from_secs(60));
        let mut drops = Drops::default();
        assert!(!drops.refuses(29));
        drops.lost(29, soon);
        assert!(!drops.refuses(29), "once may be anything");
        drops.lost(29, soon);
        assert!(!drops.refuses(30), "another one is not to blame");
        assert!(drops.refuses(29));
        assert!(!drops.refuses(29), "it is tried again later");
        drops.lost(29, soon);
        assert!(drops.refuses(29));
        // One that played for a while was not refused.
        drops.lost(29, late);
        drops.lost(29, soon);
        assert!(!drops.refuses(29));
    }

    #[test]
    fn the_rate_follows_the_mixer_only_through_android() {
        assert_eq!(Rate::Auto.aim(Some(48_000), false), Aim::Own);
        assert_eq!(Rate::Android.aim(Some(48_000), false), Aim::Fixed(48_000));
        assert_eq!(Rate::Android.aim(None, false), Aim::Own);
        assert_eq!(Rate::Android.aim(Some(48_000), true), Aim::Own);
        assert_eq!(Rate::Fixed(96_000).aim(None, true), Aim::Fixed(96_000));
        assert_eq!(Rate::Up(384_000).aim(None, true), Aim::Up(384_000));
        assert_eq!(Rate::Up(384_000).aim(Some(48_000), false), Aim::Own);
        assert_eq!(rates(None)[..2], [Rate::Auto, Rate::Android]);
        let own = [44_100, 384_000];
        assert_eq!(rates(Some(&own))[1..], own.map(Rate::Fixed));
        assert_eq!(rates(Some(&[])), [Rate::Auto], "not known yet");
        assert_eq!(Rate::Fixed(44_100).label(None), "44,1 kHz");
    }

    #[test]
    fn both_truths_about_the_rate_are_told() {
        let outs = read(LIST);
        let text = after(96_000, Some(48_000), Some(&outs[1]));
        assert!(text.contains("entrega 96 kHz") && text.contains("48 kHz"));
        assert!(text.contains("WH-1000XM5 aceita 44,1, 48 kHz"), "{text}");
        assert!(after(48_000, Some(48_000), None).contains("não precisa reamostrar"));
        assert!(after(48_000, None, None).contains("não informou"));
    }
}
