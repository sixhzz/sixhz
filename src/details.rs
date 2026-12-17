//! "Detalhes do arquivo": what is known of one file, from the library, its tags and header, the
//! checks and the measures. The file is read in the background when the window opens.

use crate::app::App;
use crate::library::Track;
use crate::loudness::{Gain, Gains};
use crate::pages::note;
use crate::theme::theme;
use crate::verify::Verdict;
use crate::widgets::*;
use eframe::egui::{self, Align, Context, Id, Label, Layout, RichText, Ui, vec2};
use lofty::config::ParseOptions;
use lofty::prelude::*;

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};

const NAMES: f32 = 132.0;

/// What only the file itself can say.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Facts {
    pub channels: Option<u8>,
    pub kbps: Option<u32>,
    pub encoder: Option<String>,
    /// FLAC's signature of its audio: all zeros when the encoder left it empty.
    pub md5: Option<[u8; 16]>,
    /// From the ReplayGain tags.
    pub gains: Gains,
}

/// What the app already knew when the window opened.
#[derive(Default)]
pub struct Known {
    pub verdict: Option<Verdict>,
    /// Measured, or from the tags, by the loudness job.
    pub gains: Gains,
    pub dr: String,
    /// Whether it is what it says, see `origin.rs`.
    pub origin: String,
}

pub struct Details {
    pub track: Arc<Track>,
    known: Known,
    facts: Option<Facts>,
    reading: Option<Receiver<Facts>>,
}

impl Details {
    pub fn open(ctx: &Context, track: Arc<Track>, known: Known) -> Details {
        let (tx, reading) = mpsc::channel();
        if let Some(path) = track.id.file().map(Path::to_path_buf) {
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                // A file that makes the reader panic still gets its window.
                let facts = catch_unwind(AssertUnwindSafe(|| read(&path)));
                drop(tx.send(facts.unwrap_or_default()));
                ctx.request_repaint();
            });
        }
        Details {
            track,
            known,
            facts: None,
            reading: Some(reading),
        }
    }

    fn poll(&mut self) {
        let Some(reading) = &self.reading else {
            return;
        };
        match reading.try_recv() {
            Ok(facts) => self.facts = Some(facts),
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => self.facts = Some(Facts::default()),
        }
        self.reading = None;
    }

    /// The name of each line and what it says.
    pub fn rows(&self) -> Vec<(&'static str, String)> {
        rows(&self.track, self.facts.as_ref(), &self.known)
    }
}

pub fn read(path: &Path) -> Facts {
    let options = ParseOptions::new().read_cover_art(false);
    let file = crate::dsd::tags(path, options).ok();
    let dsd = crate::dsd::head_of(path).and_then(Result::ok);
    let props = file.as_ref().map(|f| f.properties());
    let tag = |key: ItemKey| {
        let mut tags = file.as_ref()?.tags().iter();
        tags.find_map(|t| t.get_string(key).map(str::to_string))
    };
    // A FLAC's vendor string comes as the encoder software when no tag names one.
    let encoder = (tag(ItemKey::EncoderSoftware))
        .or_else(|| lame(path))
        .or_else(|| tag(ItemKey::EncoderSettings));
    Facts {
        channels: match dsd {
            Some(head) => u8::try_from(head.channels).ok(),
            None => props.and_then(|p| p.channels()),
        },
        kbps: match dsd {
            Some(head) => Some(head.kbps()),
            None => props.and_then(|p| p.audio_bitrate().or(p.overall_bitrate())),
        },
        encoder: encoder
            .map(|e| e.trim().to_string())
            .filter(|e| !e.is_empty()),
        md5: crate::verify::flac_promise(path).map(|p| p.md5),
        gains: crate::loudness::tagged(tag),
    }
}

/// The encoder an MP3 names in the header of its first frame, such as "LAME3.100".
fn lame(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut head = [0; 10];
    file.read_exact(&mut head).ok()?;
    let skip = match &head[..3] {
        b"ID3" => {
            10 + head[6..]
                .iter()
                .fold(0u64, |n, b| n << 7 | (*b & 0x7f) as u64)
        }
        _ => 0,
    };
    file.seek(SeekFrom::Start(skip)).ok()?;
    let mut frame = Vec::new();
    file.take(4096).read_to_end(&mut frame).ok()?;
    lame_in(&frame)
}

fn lame_in(frame: &[u8]) -> Option<String> {
    let find = |what: &[u8], from: usize| {
        let rest = frame.get(from..)?;
        Some(from + rest.windows(what.len()).position(|w| w == what)?)
    };
    let header = find(b"Xing", 0).or_else(|| find(b"Info", 0))?;
    let at = [&b"LAME"[..], b"Lavc", b"Lavf", b"GOGO"]
        .iter()
        .filter_map(|name| find(name, header))
        .min()?;
    let name: String = frame[at..(at + 9).min(frame.len())]
        .iter()
        .take_while(|b| b.is_ascii_alphanumeric() || **b == b'.')
        .map(|&b| b as char)
        .collect();
    Some(name)
}

fn rows(track: &Track, facts: Option<&Facts>, known: &Known) -> Vec<(&'static str, String)> {
    let rate = format!("{} kHz", crate::output::khz(track.rate));
    let resolution = match track.bits {
        Some(1) => {
            let mega = f64::from(track.rate) / 1e6;
            format!("1 bit / {} MHz", crate::eq::decimal(mega, 1))
        }
        Some(bits) => format!("{bits} bits / {rate}"),
        None => rate,
    };
    let kbps = facts.and_then(|f| f.kbps).unwrap_or(track.kbps);
    let mut rows = vec![("Formato", track.codec.clone()), ("Resolução", resolution)];
    rows.extend(
        facts
            .and_then(|f| f.channels)
            .map(|c| ("Canais", channels(c))),
    );
    rows.push(("Taxa de bits", format!("{kbps} kbps")));
    rows.push(("Duração", clock(track.seconds)));
    rows.push(("Tamanho", megabytes(track.size)));
    rows.extend(
        facts
            .and_then(|f| f.encoder.clone())
            .map(|e| ("Codificador", e)),
    );
    rows.extend(
        facts
            .and_then(|f| f.md5)
            .map(|m| ("Assinatura MD5", signature(m))),
    );
    rows.extend(known.verdict.map(|v| ("Verificação", verdict(v))));
    let tagged = facts.map(|f| f.gains).unwrap_or_default();
    let gains = Gains {
        track: known.gains.track.or(tagged.track),
        album: known.gains.album.or(tagged.album),
    };
    rows.extend(replay_gain(gains).map(|g| ("ReplayGain", g)));
    rows.push(("Faixa dinâmica", known.dr.clone()));
    rows.push(("Origem do som", known.origin.clone()));
    rows
}

fn channels(n: u8) -> String {
    match n {
        1 => "1 (mono)".into(),
        2 => "2 (estéreo)".into(),
        n => n.to_string(),
    }
}

/// As Explorer counts them, in 1024 × 1024 bytes.
fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0).replace('.', ",")
}

fn signature(md5: [u8; 16]) -> String {
    if md5 == [0; 16] {
        return "Não gravada pelo codificador".into();
    }
    md5.iter().map(|b| format!("{b:02x}")).collect()
}

fn verdict(verdict: Verdict) -> String {
    match verdict {
        Verdict::Intact => "Áudio íntegro, confere com a assinatura".into(),
        Verdict::Unsigned => "Lido até o fim, sem assinatura para conferir".into(),
        other => other.problem().unwrap_or_default(),
    }
}

/// "Faixa -6,5 dB, álbum -7,1 dB".
fn replay_gain(gains: Gains) -> Option<String> {
    let db = |g: Gain| format!("{:+.1} dB", g.db).replace('.', ",");
    let parts: Vec<String> = [("Faixa", gains.track), ("álbum", gains.album)]
        .into_iter()
        .filter_map(|(name, g)| Some(format!("{name} {}", db(g?))))
        .collect();
    let text = parts.join(", ");
    // Capital only at the start, whichever comes first.
    let mut chars = text.chars();
    let first = chars.next()?;
    Some(first.to_uppercase().chain(chars).collect())
}

impl App {
    pub fn open_details(&mut self, ctx: &Context, track: Arc<Track>) {
        self.dynamics.hurry(&track.id);
        self.origins.hurry(&track.id);
        let known = Known {
            verdict: self.verifier.verdict(&track),
            gains: self.levels.gains(&self.lib, &track),
            dr: String::new(),
            origin: String::new(),
        };
        self.details = Some(Details::open(ctx, track, known));
    }

    /// The window, while it is open.
    pub fn details(&mut self, ctx: &Context) {
        let Some(mut shown) = self.details.take() else {
            return;
        };
        shown.poll();
        shown.known.dr = self.dynamics.describe(&shown.track);
        shown.known.origin = self.origins.describe(&shown.track);
        let width = (ctx.content_rect().width() - 96.0).clamp(280.0, 460.0);
        let mut close = false;
        let modal = egui::Modal::new(Id::unique("file-details")).show(ctx, |ui| {
            ui.set_width(width);
            ui.label(RichText::new("Detalhes do arquivo").font(serif(22.0)));
            let name = format!("{} · {}", shown.track.title, shown.track.artist);
            ui.add(Label::new(RichText::new(name).color(theme().muted)).truncate());
            ui.add_space(10.0);
            for (name, value) in shown.rows() {
                row(ui, name, value);
            }
            if let Some(path) = shown.track.id.file() {
                row(ui, "Arquivo", path.display().to_string());
            }
            if shown.facts.is_none() {
                note(ui, "Lendo o arquivo…");
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let path = shown.track.id.file();
                if let Some(path) = path
                    && secondary_button(ui, icon::FOLDER, "Abrir pasta").clicked()
                {
                    crate::pages::show_in_explorer(path);
                }
                if secondary_button(ui, icon::CHART, "Espectrograma").clicked() {
                    (self.actions).push(crate::app::Action::Spectrum(shown.track.clone()));
                    close = true;
                }
                if close {
                    return;
                }
                close = secondary_button(ui, "", "Fechar").clicked();
            });
        });
        if !close && !modal.should_close() {
            self.details = Some(shown);
        }
    }
}

impl App {
    /// The spectrogram, while it is open.
    pub fn spectrum_window(&mut self, ctx: &Context) {
        let Some(mut look) = self.spectrum.take() else {
            return;
        };
        let screen = ctx.content_rect().size();
        let size = vec2(
            (screen.x - 120.0).clamp(300.0, 980.0),
            (screen.y - 260.0).clamp(180.0, 520.0),
        );
        let mut close = false;
        let modal = egui::Modal::new(Id::unique("spectrum")).show(ctx, |ui| {
            ui.set_width(size.x);
            ui.label(RichText::new("Espectrograma").font(serif(22.0)));
            let name = format!("{} · {}", look.track.title, look.track.artist);
            ui.add(Label::new(RichText::new(name).color(theme().muted)).truncate());
            ui.add_space(8.0);
            look.show(ui, size);
            ui.add_space(4.0);
            let under = match look.verdict() {
                Some(text) => text,
                None if look.is_ready() => String::new(),
                None => "Lendo o arquivo inteiro…".into(),
            };
            ui.add(Label::new(under).wrap());
            note(
                ui,
                "Quanto mais claro, mais forte o som. Num MP3 convertido, tudo acima de uma linha \
                 fica escuro do começo ao fim.",
            );
            ui.add_space(8.0);
            close = secondary_button(ui, "", "Fechar").clicked();
        });
        if !close && !modal.should_close() {
            self.spectrum = Some(look);
        }
    }
}

impl App {
    /// The comparison of an album with the rips of others, while it is open.
    pub fn rip_window(&mut self, ctx: &Context) {
        let Some(mut check) = self.rip.take() else {
            return;
        };
        let screen = ctx.content_rect().size();
        let mut close = false;
        let modal = egui::Modal::new(Id::unique("rip")).show(ctx, |ui| {
            ui.set_width((screen.x - 96.0).clamp(280.0, 480.0));
            ui.label(RichText::new("AccurateRip").font(serif(22.0)));
            ui.add(Label::new(RichText::new(&check.title).color(theme().muted)).truncate());
            ui.add_space(8.0);
            egui::ScrollArea::vertical()
                .max_height((screen.y - 260.0).max(120.0))
                .auto_shrink([false, true])
                .show(ui, |ui| check.show(ui));
            ui.add_space(8.0);
            close = secondary_button(ui, "", "Fechar").clicked();
        });
        if !close && !modal.should_close() {
            self.rip = Some(check);
        }
    }
}

/// The name in a narrow column, and what it says beside it, which can be copied.
fn row(ui: &mut Ui, name: &str, value: String) {
    ui.horizontal_top(|ui| {
        let layout = Layout::top_down(Align::Min);
        ui.allocate_ui_with_layout(vec2(NAMES, 0.0), layout, |ui| {
            ui.set_width(NAMES);
            ui.label(RichText::new(name).color(theme().muted));
        });
        ui.add(Label::new(value).selectable(true).wrap());
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::TrackId;

    fn song() -> Track {
        Track {
            id: TrackId::new("C:/m/a.flac"),
            title: "Neblina".into(),
            codec: "FLAC".into(),
            bits: Some(24),
            rate: 96_000,
            kbps: 2_000,
            seconds: 252.4,
            size: 75_917_722,
            ..Default::default()
        }
    }

    #[test]
    fn the_details_read_plainly() {
        let gain = |db| Some(Gain { db, peak: None });
        let facts = Facts {
            channels: Some(2),
            kbps: Some(2_304),
            encoder: Some("reference libFLAC 1.4.3 20230623".into()),
            md5: Some([0xab; 16]),
            gains: Gains {
                track: gain(-6.48),
                album: gain(-7.1),
            },
        };
        let known = Known {
            verdict: Some(Verdict::Intact),
            gains: Gains::default(),
            dr: "DR 9".into(),
            origin: "Nada suspeito".into(),
        };
        let rows = rows(&song(), Some(&facts), &known);
        let wanted = [
            ("Formato", "FLAC"),
            ("Resolução", "24 bits / 96 kHz"),
            ("Canais", "2 (estéreo)"),
            ("Taxa de bits", "2304 kbps"),
            ("Duração", "4:12"),
            ("Tamanho", "72,4 MB"),
            ("Codificador", "reference libFLAC 1.4.3 20230623"),
            ("Assinatura MD5", &"ab".repeat(16)),
            ("Verificação", "Áudio íntegro, confere com a assinatura"),
            ("ReplayGain", "Faixa -6,5 dB, álbum -7,1 dB"),
            ("Faixa dinâmica", "DR 9"),
            ("Origem do som", "Nada suspeito"),
        ];
        let rows: Vec<(&str, &str)> = rows.iter().map(|(n, v)| (*n, v.as_str())).collect();
        assert_eq!(rows, wanted);
    }

    #[test]
    fn what_is_not_known_is_left_out_or_said() {
        let lossy = Track {
            codec: "MP3".into(),
            bits: None,
            rate: 44_100,
            kbps: 320,
            ..song()
        };
        let measured = Known {
            verdict: Some(Verdict::Short),
            gains: Gains {
                track: None,
                album: Some(Gain {
                    db: 1.04,
                    peak: None,
                }),
            },
            dr: "Ainda não medida".into(),
            origin: "Formato com perda".into(),
        };
        let facts = Facts {
            md5: None,
            ..Default::default()
        };
        let rows = rows(&lossy, Some(&facts), &measured);
        let names: Vec<&str> = rows.iter().map(|r| r.0).collect();
        assert_eq!(
            names,
            [
                "Formato",
                "Resolução",
                "Taxa de bits",
                "Duração",
                "Tamanho",
                "Verificação",
                "ReplayGain",
                "Faixa dinâmica",
                "Origem do som"
            ]
        );
        assert_eq!(rows[1].1, "44,1 kHz");
        assert_eq!(rows[2].1, "320 kbps");
        assert_eq!(rows[5].1, "O arquivo termina antes do esperado");
        assert_eq!(rows[6].1, "Álbum +1,0 dB");
        assert_eq!(rows[7].1, "Ainda não medida");
        assert_eq!(signature([0; 16]), "Não gravada pelo codificador");
        assert_eq!(channels(6), "6");
    }

    #[test]
    fn the_lame_header_names_the_encoder() {
        let mut frame = vec![0xff, 0xfb, 0x90, 0x64];
        frame.extend([0; 32]);
        frame.extend(b"Info");
        frame.extend([0; 116]);
        frame.extend(b"LAME3.100\x00\x01");
        assert_eq!(lame_in(&frame).as_deref(), Some("LAME3.100"));
        assert_eq!(lame_in(b"LAME3.100 without a Xing header"), None);
    }

    #[test]
    fn a_real_flac_tells_its_channels_encoder_and_signature() {
        use crate::decode::tests::temp;
        let Some(path) = crate::verify::tests::flac("details.flac", 16) else {
            return;
        };
        let facts = read(&path);
        assert_eq!(facts.channels, Some(2));
        // ffmpeg writes its own name as the vendor.
        assert!(
            facts
                .encoder
                .as_ref()
                .is_some_and(|e| e.starts_with("Lavf")),
            "{facts:?}"
        );
        assert!(facts.md5.is_some_and(|m| m != [0; 16]));
        // Not a FLAC, no signature.
        let wav = temp("details.wav");
        crate::decode::tests::write_wav(&wav, &[0; 2000], 44_100, 2, 16);
        let facts = read(&wav);
        assert_eq!((facts.channels, facts.md5), (Some(2), None));
    }
}
