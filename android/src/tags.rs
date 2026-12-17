//! Corrects what the tags of a music file say. The change is made on a copy, which is read again
//! before it takes the place of the file: the sound itself is never touched, and what the tags say
//! besides is kept. Tested on the PC, with the Windows package.

use crate::library::allow_large_covers;
use anyhow::{Context, Result, ensure};
use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::{FileType, TaggedFile};
use lofty::flac::FlacFile;
use lofty::ogg::tag::VorbisComments;
use lofty::ogg::{OggPictureStorage, OpusFile, VorbisFile};
use lofty::picture::{MimeType, Picture, PictureInformation, PictureType};
use lofty::prelude::*;
use lofty::probe::Probe;
use lofty::tag::Tag;
use std::fs::{File, OpenOptions};
use std::path::Path;

/// What becomes of the cover.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Cover {
    #[default]
    Keep,
    /// A JPEG or a PNG.
    New(Vec<u8>),
}

/// What to write. None leaves it as it is, and an empty text takes it away.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Change {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub year: Option<String>,
    pub number: Option<String>,
    pub cover: Cover,
}

impl Change {
    #[cfg_attr(windows, allow(dead_code))]
    pub fn is_empty(&self) -> bool {
        *self == Change::default()
    }

    fn texts(&self, tag: &mut Tag) {
        let mut set = |key: ItemKey, text: &Option<String>| {
            if let Some(text) = text {
                tag.remove_key(key);
                if !text.trim().is_empty() {
                    tag.insert_text(key, text.trim().to_string());
                }
            }
        };
        set(ItemKey::TrackTitle, &self.title);
        set(ItemKey::TrackArtist, &self.artist);
        set(ItemKey::AlbumTitle, &self.album);
        set(ItemKey::AlbumArtist, &self.album_artist);
        set(ItemKey::RecordingDate, &self.year);
        // The library reads the first of these that is there.
        if self.year.is_some() {
            set(ItemKey::Year, &None.or(Some(String::new())));
        }
        if let Some(number) = &self.number {
            match number.trim().parse() {
                Ok(n) if n > 0 => tag.set_track(n),
                _ => tag.remove_track(),
            }
        }
    }

    fn picture(&self) -> Result<Option<Picture>> {
        let Cover::New(bytes) = &self.cover else {
            return Ok(None);
        };
        let kind = match bytes.get(..4) {
            Some(b"\x89PNG") => MimeType::Png,
            Some([0xFF, 0xD8, ..]) => MimeType::Jpeg,
            _ => anyhow::bail!("a imagem não é JPEG nem PNG"),
        };
        let picture = Picture::unchecked(bytes.clone())
            .pic_type(PictureType::CoverFront)
            .mime_type(kind)
            .build();
        Ok(Some(picture))
    }

    fn comments(&self, comments: &mut VorbisComments) {
        let (rest, mut tag) = std::mem::take(comments).split_tag();
        self.texts(&mut tag);
        *comments = rest.merge_tag(tag);
    }
}

fn stored(store: &mut impl OggPictureStorage, picture: Picture) -> Result<()> {
    while !store.pictures().is_empty() {
        store.remove_picture(0);
    }
    let about = PictureInformation::from_picture(&picture).unwrap_or_default();
    store.insert_picture(picture, Some(about))?;
    Ok(())
}

/// Changes the tags of the file itself. Only for a copy: see [`make`].
fn write(path: &Path, change: &Change) -> Result<()> {
    allow_large_covers();
    let options = ParseOptions::new();
    let mut file = File::open(path)?;
    let kind = Probe::open(path)?.guess_file_type()?.file_type();
    let picture = change.picture()?;
    let save = WriteOptions::default();
    match kind {
        Some(FileType::Flac) => {
            let mut flac = FlacFile::read_from(&mut file, options)?;
            let mut comments = flac.remove_vorbis_comments().unwrap_or_default();
            change.comments(&mut comments);
            if let Some(picture) = picture {
                // A cover may be in the comments too, as in Ogg files.
                while !comments.pictures().is_empty() {
                    comments.remove_picture(0);
                }
                stored(&mut flac, picture)?;
            }
            flac.set_vorbis_comments(comments);
            flac.save_to_path(path, save)?;
        }
        Some(FileType::Vorbis) => {
            let mut ogg = VorbisFile::read_from(&mut file, options)?;
            change.comments(ogg.vorbis_comments_mut());
            if let Some(picture) = picture {
                stored(ogg.vorbis_comments_mut(), picture)?;
            }
            ogg.save_to_path(path, save)?;
        }
        Some(FileType::Opus) => {
            let mut opus = OpusFile::read_from(&mut file, options)?;
            change.comments(opus.vorbis_comments_mut());
            if let Some(picture) = picture {
                stored(opus.vorbis_comments_mut(), picture)?;
            }
            opus.save_to_path(path, save)?;
        }
        Some(_) => {
            let mut tagged: TaggedFile = Probe::open(path)?.options(options).read()?;
            let main = tagged.primary_tag_type();
            if tagged.tag(main).is_none() {
                // The library reads this one first: it begins with what the others say.
                let mut tag = tagged.first_tag().cloned().unwrap_or(Tag::new(main));
                tag.re_map(main);
                tagged.insert_tag(tag);
            }
            let kinds: Vec<_> = tagged.tags().iter().map(Tag::tag_type).collect();
            for kind in kinds {
                let Some(tag) = tagged.tag_mut(kind) else {
                    continue;
                };
                change.texts(tag);
                if kind == main
                    && let Some(picture) = &picture
                {
                    while tag.picture_count() > 0 {
                        tag.remove_picture(0);
                    }
                    tag.push_picture(picture.clone());
                }
            }
            tagged.save_to_path(path, save)?;
        }
        None => anyhow::bail!("não é um arquivo de música que o sixhz saiba editar"),
    }
    OpenOptions::new().write(true).open(path)?.sync_all()?;
    Ok(())
}

/// What must be the same before and after: the length and the format of the sound.
fn sound(path: &Path) -> Result<impl PartialEq> {
    let options = ParseOptions::new().read_cover_art(false);
    let file = Probe::open(path)?.options(options).read()?;
    let about = file.properties();
    Ok((
        about.duration().as_millis(),
        about.sample_rate(),
        about.bit_depth(),
        about.channels(),
    ))
}

/// Writes at `copy` the file `path` with the change made, and checks that it can still be read and
/// that the sound has the same length and format.
pub fn make(path: &Path, change: &Change, copy: &Path) -> Result<()> {
    ensure!(
        crate::dsd::head_of(path).is_none(),
        "o sixhz não muda as informações de arquivos DSD"
    );
    std::fs::copy(path, copy).context("não foi possível copiar o arquivo")?;
    write(copy, change).context("as informações não puderam ser gravadas")?;
    ensure!(
        sound(path)? == sound(copy)?,
        "o arquivo mudado não ficou igual ao original"
    );
    ensure!(
        crate::library::read(copy).is_ok(),
        "o arquivo mudado não pôde ser lido"
    );
    Ok(())
}

/// Whether two files have the same bytes.
pub fn same(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::io::Read;
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut x, mut y) = (vec![0; 1 << 16], vec![0; 1 << 16]);
    loop {
        let n = a.read(&mut x)?;
        if n == 0 {
            return Ok(true);
        }
        b.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dsd_file_is_left_as_it_is() {
        let dir = std::env::temp_dir().join("sixhz-tags-dsd");
        std::fs::create_dir_all(&dir).unwrap();
        let (path, copy) = (dir.join("a.dsf"), dir.join("copy.dsf"));
        std::fs::write(&path, b"DSD ").unwrap();
        let _ = std::fs::remove_file(&copy);
        let said = make(&path, &Change::default(), &copy).unwrap_err();
        assert!(said.to_string().contains("DSD"), "{said}");
        assert!(!copy.exists());
    }
    use crate::decode::tests::{ffmpeg, noise, temp, write_wav};
    use lofty::TextEncoding;
    use lofty::id3::v2::{ExtendedTextFrame, Frame, Id3v2Tag};

    fn picture() -> Vec<u8> {
        let mut out = Vec::new();
        let image = image::RgbImage::from_pixel(8, 8, image::Rgb([200, 30, 30]));
        image::codecs::jpeg::JpegEncoder::new(&mut out)
            .encode_image(&image)
            .unwrap();
        out
    }

    fn encode(wav: &Path, to: &Path, extra: &[&str]) -> bool {
        let mut args = vec!["-i", wav.to_str().unwrap()];
        args.extend(extra);
        args.push(to.to_str().unwrap());
        ffmpeg(&args)
    }

    /// The samples of a file, which no change of its tags may touch.
    fn samples(path: &Path) -> String {
        let file = path.to_str().unwrap();
        let all = ["-v", "error", "-i", file, "-map", "0:a", "-f", "md5", "-"];
        let out = std::process::Command::new("ffmpeg").args(all).output();
        String::from_utf8(out.unwrap().stdout).unwrap()
    }

    #[test]
    fn only_what_was_changed_is_different_in_every_format() {
        let dir = temp("tags");
        let wav = dir.join("a.wav");
        write_wav(&wav, &noise(44_100, 16), 44_100, 1, 16);
        for name in ["a.flac", "a.mp3", "a.m4a", "a.ogg", "a.wav", "a.aiff"] {
            let file = dir.join(name);
            let made = [
                "-metadata",
                "title=Velho",
                "-metadata",
                "artist=Ana",
                "-metadata",
                "album=Céu",
                "-metadata",
                "genre=Samba",
                "-metadata",
                "track=3",
            ];
            // Alone ffmpeg writes little more than the title in an AIFF.
            let whole = [&["-write_id3v2", "1"], &made[..]].concat();
            if name == "a.wav" {
                let mut tag = Tag::new(lofty::tag::TagType::RiffInfo);
                tag.set_title("Velho".into());
                tag.set_artist("Ana".into());
                tag.save_to_path(&file, WriteOptions::default()).unwrap();
            } else if !encode(&wav, &file, if name == "a.aiff" { &whole } else { &made }) {
                continue;
            }
            let before = samples(&file);
            let copy = dir.join(format!("novo-{name}"));
            let change = Change {
                title: Some("Título certo".into()),
                album_artist: Some("Ana e Bia".into()),
                year: Some("1999".into()),
                cover: Cover::New(picture()),
                ..Default::default()
            };
            make(&file, &change, &copy).unwrap();
            let now = crate::library::read(&copy).unwrap();
            assert_eq!(now.title, "Título certo", "{name}");
            assert_eq!(now.album_artist, "Ana e Bia", "{name}");
            assert_eq!(
                (now.artist.as_str(), now.year),
                ("Ana", Some(1999)),
                "{name}"
            );
            if name != "a.wav" {
                assert_eq!((now.album.as_str(), now.number), ("Céu", 3), "{name}");
                assert_eq!(now.genre, "Samba", "{name}");
            }
            assert_eq!(samples(&copy), before, "{name}");
            let tags = lofty::read_from_path(&copy).unwrap();
            let covers: usize = tags.tags().iter().map(|t| t.pictures().len()).sum();
            assert_eq!(covers, 1, "{name}");
            // The original is as it was.
            assert!(!same(&file, &copy).unwrap());
            assert_ne!(crate::library::read(&file).unwrap().title, "Título certo");
        }
    }

    #[test]
    fn what_the_app_does_not_know_stays_in_the_tags() {
        let dir = temp("tags-extra");
        let wav = dir.join("a.wav");
        write_wav(&wav, &noise(22_050, 16), 44_100, 1, 16);
        let (mp3, flac) = (dir.join("a.mp3"), dir.join("a.flac"));
        if !encode(&wav, &mp3, &[]) || !encode(&wav, &flac, &[]) {
            return;
        }
        let mut tag = Id3v2Tag::default();
        let text = |what: &str| {
            let frame =
                ExtendedTextFrame::new(TextEncoding::UTF8, what.to_string(), "x7".to_string());
            Frame::UserText(frame)
        };
        tag.insert(text("MEU CAMPO"));
        tag.save_to_path(&mp3, WriteOptions::default()).unwrap();
        let mut comments = VorbisComments::default();
        comments.push("MEUCAMPO".into(), "x7".into());
        comments
            .save_to_path(&flac, WriteOptions::default())
            .unwrap();
        let change = Change {
            title: Some("Sol".into()),
            number: Some("12".into()),
            ..Default::default()
        };
        for file in [&mp3, &flac] {
            let copy = file.with_file_name(format!("n-{}", file.file_name().unwrap().display()));
            make(file, &change, &copy).unwrap();
            let bytes = std::fs::read(&copy).unwrap();
            let has = |what: &[u8]| bytes.windows(what.len()).any(|w| w == what);
            assert!(has(b"x7"), "{}", copy.display());
            let now = crate::library::read(&copy).unwrap();
            assert_eq!((now.title.as_str(), now.number), ("Sol", 12));
        }
    }
}
