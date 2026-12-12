//! What the "Som" page works with: the saved presets, the curve under the finger and the numbers
//! typed on the keypad. The sound itself is made in `eq.rs`, which the Windows app shares.
//!
//! Plain Rust, without Android, so that the Windows tests build it too.

use crate::eq::{
    self, BANDS, COUNT, Equalizer, Filter, HERTZ, LIMIT, Mode, PREAMP, Parametric, Q, decimal,
    parse_decimal,
};
use eframe::egui::{Pos2, Rect, pos2};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// The bands or the filters under a name. The balance and the crossfeed belong to the listener and
/// the headphone of the moment, not to the preset.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preset {
    pub name: String,
    pub mode: Mode,
    pub bands: [f32; COUNT],
    pub parametric: Parametric,
}

impl Preset {
    fn of(name: &str, e: &Equalizer) -> Preset {
        Preset {
            name: name.to_string(),
            mode: e.mode,
            bands: e.bands,
            parametric: e.parametric.clone(),
        }
    }

    pub fn apply(&self, e: &mut Equalizer) {
        (e.on, e.mode) = (true, self.mode);
        match self.mode {
            Mode::Graphic => e.bands = self.bands,
            Mode::Parametric => e.parametric = self.parametric.clone(),
        }
    }

    /// True while the equalizer is what this preset makes of it.
    pub fn is(&self, e: &Equalizer) -> bool {
        e.mode == self.mode
            && match self.mode {
                Mode::Graphic => e.bands == self.bands,
                Mode::Parametric => e.parametric == self.parametric,
            }
    }
}

/// Keeps the equalizer under `name`, in place of one with the same name. False without a name.
pub fn keep(presets: &mut Vec<Preset>, name: &str, e: &Equalizer) -> bool {
    let name = name.trim();
    if name.is_empty() {
        return false;
    }
    let new = Preset::of(name, e);
    let same = |p: &&mut Preset| p.name.to_lowercase() == name.to_lowercase();
    match presets.iter_mut().find(same) {
        Some(old) => *old = new,
        None => presets.push(new),
    }
    true
}

/// A profile of AutoEQ from a file called `name`, or from the clipboard without one.
pub fn import(name: &str, text: Option<&str>) -> Result<Parametric, String> {
    let pasted = name.is_empty();
    let name = if pasted {
        "Perfil colado".to_string()
    } else {
        eq::profile_name(Path::new(name))
    };
    let Some(text) = text else {
        return Err("Não foi possível ler o arquivo escolhido.".into());
    };
    let found = eq::read_autoeq(text).ok_or_else(|| {
        if pasted {
            "O texto copiado não parece um perfil do AutoEQ. Copie tudo o que está no arquivo \
             ParametricEQ.txt."
                .to_string()
        } else {
            format!("“{name}” não parece um perfil do AutoEQ. Escolha o arquivo ParametricEQ.txt.")
        }
    })?;
    Ok(Parametric { name, ..found })
}

/// What acts now, as filters: the bands are peaks one octave wide.
pub fn acting(e: &Equalizer) -> Parametric {
    match e.mode {
        Mode::Parametric => e.parametric.clone(),
        Mode::Graphic => Parametric {
            filters: (BANDS.iter().zip(e.bands))
                .map(|(&hz, gain)| Filter {
                    hz,
                    gain,
                    q: std::f32::consts::SQRT_2,
                    ..Filter::default()
                })
                .collect(),
            ..Parametric::default()
        },
    }
}

/// How much the player turns everything down so that the loudest point of the curve still fits, in
/// decibels, as `eq.rs` does.
pub fn protection(p: &Parametric) -> f32 {
    let grid = (0..80).map(|i| 20.0 * 1000f64.powf(f64::from(i) / 79.0));
    let centers = p.filters.iter().map(|f| f64::from(f.hz));
    let most = (grid.chain(centers))
        .filter(|hz| (10.0..24_000.0).contains(hz))
        .map(|hz| p.decibels_at(hz))
        .fold(f64::NEG_INFINITY, f64::max);
    (f64::from(p.preamp) + most).max(0.0) as f32
}

/// The curve on screen: 20 Hz to 20 kHz across, a little more than the limit up and down.
#[derive(Clone, Copy)]
pub struct Plot(pub Rect);

const HIGHEST: f32 = 15.0;

impl Plot {
    pub fn x(&self, hz: f32) -> f32 {
        self.0.left() + (hz / 20.0).log10().clamp(0.0, 3.0) / 3.0 * self.0.width()
    }

    pub fn y(&self, db: f32) -> f32 {
        self.0.center().y - (db / HIGHEST).clamp(-1.0, 1.0) * self.0.height() / 2.0
    }

    pub fn at(&self, hz: f32, db: f32) -> Pos2 {
        pos2(self.x(hz), self.y(db))
    }

    /// The frequency and the gain under the finger, in steps that read well.
    pub fn value(&self, p: Pos2) -> (f32, f32) {
        let part = ((p.x - self.0.left()) / self.0.width()).clamp(0.0, 1.0);
        let db = (self.0.center().y - p.y) / (self.0.height() / 2.0) * HIGHEST;
        (round_hertz(20.0 * 1000f32.powf(part)), round_gain(db))
    }
}

/// Three figures are more than the ear tells apart.
fn round_hertz(hz: f32) -> f32 {
    let step = match hz {
        ..200.0 => 1.0,
        ..1000.0 => 5.0,
        ..5000.0 => 10.0,
        _ => 100.0,
    };
    ((hz / step).round() * step).clamp(*HERTZ.start(), *HERTZ.end())
}

/// Tenths of a decibel, with zero easy to hit.
fn round_gain(db: f32) -> f32 {
    let db = ((db * 10.0).round() / 10.0).clamp(-LIMIT, LIMIT);
    if db.abs() <= 0.2 { 0.0 } else { db }
}

/// The volume of a DAC, which nothing after it makes softer: a slip of the finger must not hurt.
#[derive(Default)]
pub struct Fader {
    /// The volume and the finger when the drag began.
    from: Option<(f32, f32)>,
}

impl Fader {
    /// Only a drag that begins here goes further.
    pub const CAREFUL: f32 = 0.6;

    /// The volume with the finger at `at`, a part of the length of the slider, while it drags. It
    /// moves from where the volume was, not to where the finger is.
    pub fn drag(&mut self, now: f32, at: f32) -> f32 {
        let (volume, began) = *self.from.get_or_insert((now, at));
        let top = if volume < Fader::CAREFUL - 0.005 {
            Fader::CAREFUL
        } else {
            1.0
        };
        (((volume + at - began) * 100.0).round() / 100.0).clamp(0.0, top)
    }

    /// True when the drag is held back.
    pub fn held_back(&self, at: f32) -> bool {
        (self.from).is_some_and(|(v, began)| {
            v < Fader::CAREFUL - 0.005 && v + at - began > Fader::CAREFUL + 0.03
        })
    }

    pub fn release(&mut self) {
        self.from = None;
    }

    /// A tap only lowers.
    pub fn tap(now: f32, at: f32) -> f32 {
        at.clamp(0.0, now)
    }
}

/// A number of the equalizer that is changed by buttons or typed.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Number {
    Hertz(usize),
    Gain(usize),
    Width(usize),
    Preamp,
    Band(usize),
}

impl Number {
    pub fn name(self) -> &'static str {
        match self {
            Number::Hertz(_) => "Frequência",
            Number::Gain(_) => "Ganho",
            Number::Width(_) => "Q (largura)",
            Number::Preamp => "Pré-amplificação",
            Number::Band(_) => "Ganho da banda",
        }
    }

    pub fn unit(self) -> &'static str {
        match self {
            Number::Hertz(_) => "Hz",
            Number::Width(_) => "",
            _ => "dB",
        }
    }

    pub fn range(self) -> std::ops::RangeInclusive<f32> {
        match self {
            Number::Hertz(_) => HERTZ,
            Number::Width(_) => Q,
            Number::Preamp => PREAMP,
            Number::Gain(_) | Number::Band(_) => -LIMIT..=LIMIT,
        }
    }

    pub fn can_be_negative(self) -> bool {
        *self.range().start() < 0.0
    }

    fn place(self, e: &mut Equalizer) -> Option<&mut f32> {
        let filters = &mut e.parametric.filters;
        match self {
            Number::Hertz(i) => filters.get_mut(i).map(|f| &mut f.hz),
            Number::Gain(i) => filters.get_mut(i).map(|f| &mut f.gain),
            Number::Width(i) => filters.get_mut(i).map(|f| &mut f.q),
            Number::Preamp => Some(&mut e.parametric.preamp),
            Number::Band(i) => e.bands.get_mut(i),
        }
    }

    pub fn read(self, e: &Equalizer) -> f32 {
        let filter = |i: usize| e.parametric.filters.get(i).copied().unwrap_or_default();
        match self {
            Number::Hertz(i) => filter(i).hz,
            Number::Gain(i) => filter(i).gain,
            Number::Width(i) => filter(i).q,
            Number::Preamp => e.parametric.preamp,
            Number::Band(i) => e.bands.get(i).copied().unwrap_or(0.0),
        }
    }

    /// Puts `value` in, inside what it can be, and turns the equalizer on: whoever changes it
    /// wants to hear it.
    pub fn write(self, e: &mut Equalizer, value: f32) {
        let (low, high) = self.range().into_inner();
        if let Some(place) = self.place(e)
            && value.is_finite()
        {
            *place = value.clamp(low, high);
            e.on = true;
        }
    }

    /// One press of "+" or "−": a twelfth of an octave, half a decibel, a tenth of the width.
    pub fn step(self, e: &mut Equalizer, up: bool) {
        let now = self.read(e);
        let sign = if up { 1.0 } else { -1.0 };
        let new = match self {
            Number::Hertz(_) => {
                let new = round_hertz(now * 2f32.powf(sign / 12.0));
                // Where the rounding is coarser than the step.
                if new == now { now + sign } else { new }
            }
            Number::Width(_) => {
                ((now + sign * if now < 2.0 { 0.1 } else { 0.5 }) * 100.0).round() / 100.0
            }
            _ => ((now + sign * 0.5) * 10.0).round() / 10.0,
        };
        self.write(e, new);
    }

    /// As the listener writes it, with the unit.
    pub fn text(self, value: f32) -> String {
        let sign = if value > 0.0 && self.can_be_negative() {
            "+"
        } else {
            ""
        };
        let places = match self {
            Number::Hertz(_) => 0,
            Number::Width(_) => 2,
            _ => 1,
        };
        let text = format!("{sign}{}", decimal(value.into(), places));
        match self.unit() {
            "" => text,
            unit => format!("{text} {unit}"),
        }
    }
}

/// What the keypad typed so far.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Typed(pub String);

impl Typed {
    /// A digit, a comma, `±` or `⌫`.
    pub fn key(&mut self, key: &str) {
        let text = &mut self.0;
        match key {
            "⌫" => drop(text.pop()),
            "±" => match text.strip_prefix('−') {
                Some(rest) => *text = rest.to_string(),
                None => text.insert(0, '−'),
            },
            "," if text.contains(',') => {}
            _ if text.chars().count() >= 8 => {}
            _ => text.push_str(key),
        }
    }

    pub fn value(&self) -> Option<f32> {
        parse_decimal(&self.0).map(|v| v as f32)
    }
}

/// Takes the filter `i` out, and says which one is chosen then.
pub fn remove(p: &mut Parametric, i: usize) -> Option<usize> {
    if i < p.filters.len() {
        p.filters.remove(i);
    }
    (!p.filters.is_empty()).then(|| i.min(p.filters.len() - 1))
}

/// Adds a filter where there is the most room between the others, so that it can be grabbed. None
/// when there are already as many as the player takes.
pub fn add(e: &mut Equalizer) -> Option<usize> {
    let filters = &mut e.parametric.filters;
    if filters.len() >= COUNT {
        return None;
    }
    let mut places: Vec<f32> = filters.iter().map(|f| f.hz.clamp(20.0, 20_000.0)).collect();
    places.extend([20.0, 20_000.0]);
    places.sort_by(f32::total_cmp);
    let hz = if filters.is_empty() {
        1000.0
    } else {
        let widest = places
            .windows(2)
            .max_by(|a, b| (a[1] / a[0]).total_cmp(&(b[1] / b[0])));
        widest.map_or(1000.0, |w| round_hertz((w[0] * w[1]).sqrt()))
    };
    filters.push(Filter {
        hz,
        q: 1.0,
        ..Filter::default()
    });
    e.on = true;
    Some(filters.len() - 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eq::Kind;
    use eframe::egui::vec2;

    fn peak(hz: f32, gain: f32) -> Filter {
        Filter {
            hz,
            gain,
            q: 1.0,
            ..Default::default()
        }
    }

    fn with(filters: &[Filter]) -> Equalizer {
        Equalizer {
            mode: Mode::Parametric,
            parametric: Parametric {
                filters: filters.to_vec(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn a_preset_is_kept_under_its_name_and_comes_back_whole() {
        let mut presets = Vec::new();
        let mut e = with(&[peak(100.0, 3.0)]);
        e.balance = 0.4;
        assert!(!keep(&mut presets, "  ", &e), "a preset needs a name");
        assert!(keep(&mut presets, " Carro ", &e));
        e.parametric.filters[0].gain = -2.0;
        assert!(keep(&mut presets, "carro", &e), "the same name is replaced");
        assert_eq!(presets.len(), 1);
        let text = serde_json::to_string(&presets).unwrap();
        let back: Vec<Preset> = serde_json::from_str(&text).unwrap();
        let mut other = Equalizer {
            balance: -1.0,
            ..Default::default()
        };
        assert!(!back[0].is(&other));
        back[0].apply(&mut other);
        assert!(back[0].is(&other) && other.on);
        assert_eq!(other.parametric.filters[0].gain, -2.0);
        assert_eq!(other.balance, -1.0, "the balance is not of the preset");
    }

    #[test]
    fn a_profile_comes_from_a_file_or_from_the_clipboard() {
        let text = "Preamp: -6.2 dB\nFilter 1: ON PK Fc 105 Hz Gain 2.4 dB Q 0.70\n";
        let file = import("Sennheiser HD 600 ParametricEQ.txt", Some(text)).unwrap();
        assert_eq!(file.name, "Sennheiser HD 600");
        assert_eq!((file.preamp, file.filters.len()), (-6.2, 1));
        assert_eq!(import("", Some(text)).unwrap().name, "Perfil colado");
        assert!(
            import("foto.txt", Some("nada"))
                .unwrap_err()
                .contains("“foto”")
        );
        assert!(import("", Some("")).unwrap_err().contains("copiado"));
        assert!(import("x.txt", None).is_err());
    }

    #[test]
    fn the_protection_is_what_the_player_takes_off() {
        assert_eq!(protection(&Parametric::default()), 0.0);
        let mut p = with(&[peak(1000.0, 6.0)]).parametric;
        assert!((protection(&p) - 6.0).abs() < 0.05);
        p.preamp = -4.0;
        assert!((protection(&p) - 2.0).abs() < 0.05);
        p.preamp = -8.0;
        assert_eq!(protection(&p), 0.0);
        p.filters[0].on = false;
        p.preamp = 3.0;
        assert!((protection(&p) - 3.0).abs() < 0.05);
        // The bands count as the player makes them.
        let mut e = Equalizer::default();
        e.bands[5] = 6.0;
        assert!((protection(&acting(&e)) - 6.0).abs() < 0.2);
    }

    #[test]
    fn a_point_goes_where_the_finger_is() {
        let plot = Plot(Rect::from_min_size(pos2(40.0, 10.0), vec2(300.0, 150.0)));
        for (hz, db) in [(20.0, 0.0), (105.0, 5.5), (1000.0, -12.0), (10_000.0, 3.0)] {
            let (x, y) = plot.value(plot.at(hz, db));
            assert!((x / hz - 1.0).abs() < 0.02, "{hz}: {x}");
            assert!((y - db).abs() < 0.11, "{db}: {y}");
        }
        // Outside the panel it stops at the edges.
        assert_eq!(plot.value(pos2(-500.0, -500.0)), (20.0, LIMIT));
        assert_eq!(plot.value(pos2(9000.0, 900.0)), (20_000.0, -LIMIT));
    }

    #[test]
    fn the_volume_of_a_dac_never_jumps_up_under_the_finger() {
        assert_eq!(Fader::tap(0.2, 0.95), 0.2, "a tap made it louder");
        assert_eq!(Fader::tap(0.5, 0.1), 0.1);
        let mut fader = Fader::default();
        // The finger lands far from the knob: nothing happens until it moves.
        assert_eq!(fader.drag(0.2, 0.9), 0.2);
        assert_eq!(fader.drag(0.2, 1.0), 0.3);
        assert_eq!(fader.drag(0.3, 0.6), 0.0);
        fader.release();
        assert_eq!(fader.drag(0.3, 0.1), 0.3);
        assert_eq!(fader.drag(0.3, 0.9), Fader::CAREFUL, "one drag goes so far");
        assert!(fader.held_back(0.9) && !fader.held_back(0.3));
        fader.release();
        // Another one, on purpose, goes on from there.
        assert_eq!(fader.drag(Fader::CAREFUL, 0.6), Fader::CAREFUL);
        assert_eq!(fader.drag(Fader::CAREFUL, 1.0), 1.0);
        assert!(!fader.held_back(1.0));
    }

    #[test]
    fn numbers_are_stepped_typed_and_kept_in_range() {
        let mut e = with(&[peak(100.0, 0.0)]);
        Number::Gain(0).step(&mut e, true);
        assert_eq!(e.parametric.filters[0].gain, 0.5);
        assert!(e.on, "a change is wanted to be heard");
        for _ in 0..12 {
            Number::Hertz(0).step(&mut e, true);
        }
        let hz = e.parametric.filters[0].hz;
        assert!((190.0..=210.0).contains(&hz), "an octave up: {hz}");
        Number::Hertz(0).write(&mut e, 90_000.0);
        assert_eq!(e.parametric.filters[0].hz, *HERTZ.end());
        Number::Hertz(0).step(&mut e, false);
        assert!(e.parametric.filters[0].hz < *HERTZ.end());
        Number::Hertz(0).write(&mut e, 10.0);
        Number::Hertz(0).step(&mut e, true);
        assert!(e.parametric.filters[0].hz > 10.0);
        Number::Band(3).write(&mut e, 40.0);
        assert_eq!(e.bands[3], LIMIT);
        assert_eq!(Number::Band(3).name(), "Ganho da banda");
        Number::Width(0).write(&mut e, 0.1);
        Number::Width(0).step(&mut e, false);
        assert_eq!(e.parametric.filters[0].q, 0.1);
        // A filter that is not there any more.
        Number::Gain(7).write(&mut e, 3.0);
        assert_eq!(Number::Gain(7).read(&e), 0.0);
        assert_eq!(Number::Gain(0).text(-2.5), "−2,5 dB");
        assert_eq!(Number::Preamp.text(3.0), "+3,0 dB");
        assert_eq!(Number::Hertz(0).text(105.0), "105 Hz");
        assert_eq!(Number::Width(0).text(0.7), "0,70");

        let mut typed = Typed::default();
        for key in ["6", ",", "2", ",", "5", "±", "⌫"] {
            typed.key(key);
        }
        assert_eq!((typed.0.as_str(), typed.value()), ("−6,2", Some(-6.2)));
        typed.key("±");
        assert_eq!(typed.value(), Some(6.2));
        assert_eq!(Typed::default().value(), None);
        assert_eq!(Typed("−".into()).value(), None);
    }

    #[test]
    fn a_new_filter_finds_room_and_ten_are_the_most() {
        let mut e = with(&[]);
        assert_eq!(add(&mut e), Some(0));
        assert_eq!(e.parametric.filters[0].hz, 1000.0);
        assert_eq!(e.parametric.filters[0].kind, Kind::Peak);
        let second = add(&mut e).unwrap();
        let hz = e.parametric.filters[second].hz;
        assert!(hz < 300.0 || hz > 3000.0, "on top of the other: {hz}");
        while add(&mut e).is_some() {}
        assert_eq!(e.parametric.filters.len(), COUNT);
        assert_eq!(remove(&mut e.parametric, 9), Some(8));
        assert_eq!(remove(&mut e.parametric, 0), Some(0));
        while remove(&mut e.parametric, 0).is_some() {}
        assert!(e.parametric.filters.is_empty());
    }
}
