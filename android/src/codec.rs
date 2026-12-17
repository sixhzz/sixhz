//! The codec that carries the sound to Bluetooth headphones, read from the words Android uses for
//! it. `Codec.java` gets them, when Android gives them at all.
//!
//! Plain Rust, without Android, so that the Windows tests build it too.

/// What is known of the codec in use.
#[derive(Clone, PartialEq, Debug, Default)]
pub enum Codec {
    /// Not yet: Android was only just asked.
    #[default]
    Unknown,
    /// The app may not ask Android about Bluetooth.
    Ask,
    /// Android tells it only to an app that is linked to the headphones.
    Link,
    /// This phone does not say.
    Untold,
    Is(String),
}

/// Reads the answer of `Codec.java`.
pub fn read(text: &str) -> Codec {
    match text {
        "" => Codec::Unknown,
        "ask" => Codec::Ask,
        "link" => Codec::Link,
        _ => describe(text).map_or(Codec::Untold, Codec::Is),
    }
}

/// From a text like `{mCodecConfig:{codecName:LDAC,mCodecType:4,…,mSampleRate:0x8(96000),
/// mBitsPerSample:0x4(32),…,mCodecSpecific1:1000,…},mCodecsLocalCapabilities:[…]}`. The first
/// codec in it is the one in use; the others are what the phone and the headphones can do.
fn describe(status: &str) -> Option<String> {
    let start = status.find("odecName:").or(status.find("odecType:"))?;
    let used = &status[start..];
    let used = &used[..used.find('}').unwrap_or(used.len())];
    let value = |key: &str| {
        let at = used.find(key)? + key.len();
        used[at..].split(',').next().map(str::trim)
    };
    let name = codec_name(
        value("odecName:").unwrap_or_default(),
        value("mCodecType:").and_then(|t| t.parse().ok()),
    )?;
    let mut parts = vec![name.to_string()];
    // `0x8(96000)`; a bar between several means that none was settled.
    let number = |key: &str| -> Option<u32> {
        let text = value(key)?;
        let inside = text.split_once('(')?.1.trim_end_matches(')');
        inside.parse().ok().filter(|n| *n > 0)
    };
    let rate = number("mSampleRate:").map(|r| format!("{} kHz", crate::output::khz(r)));
    let bits = number("mBitsPerSample:").map(|b| format!("{b} bits"));
    let both: Vec<String> = rate.into_iter().chain(bits).collect();
    if !both.is_empty() {
        parts.push(both.join(" / "));
    }
    if name == "LDAC" {
        let quality = value("mCodecSpecific1:").and_then(|q| q.parse::<i64>().ok());
        let speed = match quality {
            Some(1000) => Some("990 kbps"),
            Some(1001) => Some("660 kbps"),
            Some(1002) => Some("330 kbps"),
            Some(1003) => Some("taxa automática"),
            _ => None,
        };
        parts.extend(speed.map(String::from));
    }
    Some(parts.join(" · "))
}

/// The name people know the codec by. The number is what counts when Android has no name for it.
fn codec_name(name: &str, number: Option<u32>) -> Option<&str> {
    let known = !name.is_empty() && !name.contains("INVALID") && !name.contains("UNKNOWN");
    if known {
        return Some(match name {
            "aptX Adaptive" | "aptX" | "aptX HD" | "LDAC" | "SBC" | "AAC" => name,
            "SSC" => "Samsung Seamless (SSC)",
            other => other,
        });
    }
    match number? {
        0 => Some("SBC"),
        1 => Some("AAC"),
        2 => Some("aptX"),
        3 => Some("aptX HD"),
        4 => Some("LDAC"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is(text: &str) -> Codec {
        Codec::Is(text.into())
    }

    #[test]
    fn the_codec_in_use_is_read_and_not_one_the_phone_could_use() {
        let status = "{mCodecConfig:{codecName:LDAC,mCodecType:4,mCodecPriority:1000000,\
            mSampleRate:0x8(96000),mBitsPerSample:0x4(32),mChannelMode:0x2(STEREO),\
            mCodecSpecific1:1000,mCodecSpecific2:0},mCodecsLocalCapabilities:[{codecName:SBC,\
            mCodecType:0,mSampleRate:0x1(44100)}]}";
        assert_eq!(read(status), is("LDAC · 96 kHz / 32 bits · 990 kbps"));
        let aac = "{mCodecConfig:{codecName:AAC,mCodecType:1,mCodecPriority:1,\
            mSampleRate:0x1(44100),mBitsPerSample:0x1(16),mCodecSpecific1:0},x:[]}";
        assert_eq!(read(aac), is("AAC · 44,1 kHz / 16 bits"));
    }

    #[test]
    fn a_codec_android_has_no_name_for_is_known_by_its_number() {
        let aptx = "{mCodecConfig:{codecName:UNKNOWN CODEC(3),mCodecType:3,mSampleRate:0x0(NONE)}}";
        assert_eq!(read(aptx), is("aptX HD"));
        let other = "{mCodecConfig:{codecName:UNKNOWN CODEC(99),mCodecType:99}}";
        assert_eq!(read(other), Codec::Untold);
        let maker =
            "{mCodecConfig:{codecName:LHDC V5,mCodecType:9,mSampleRate:0x1|0x2(44100|48000)}}";
        assert_eq!(read(maker), is("LHDC V5"));
    }

    #[test]
    fn what_is_missing_is_said_and_nothing_strange_breaks_it() {
        assert_eq!(read(""), Codec::Unknown);
        assert_eq!(read("ask"), Codec::Ask);
        assert_eq!(read("link"), Codec::Link);
        for odd in [
            "untold",
            "null",
            "codecName:",
            "{mCodecType:",
            "codecName:}",
            "ção",
        ] {
            assert_eq!(read(odd), Codec::Untold, "{odd}");
        }
    }
}
