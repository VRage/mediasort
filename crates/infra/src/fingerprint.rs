//! [`Fingerprinter`] in pure Rust: Symphonia decodes the audio, rusty-chromaprint computes the
//! Chromaprint fingerprint – the same one `fpcalc` prints, without an extra program to install.

use std::fs::File;
use std::path::Path;

use base64::Engine;
use mediasort_application::ports::{Fingerprint, Fingerprinter, PortError};
use rusty_chromaprint::{Configuration, FingerprintCompressor};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_NULL, DecoderOptions};
use symphonia::core::errors::Error;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

/// Like `fpcalc`: only the first two minutes are fingerprinted.
const MAX_SECONDS: u64 = 120;

#[derive(Debug, Clone, Copy, Default)]
pub struct ChromaprintFingerprinter;

impl Fingerprinter for ChromaprintFingerprinter {
    fn fingerprint(&self, path: &Path) -> Result<Fingerprint, PortError> {
        fingerprint(path).map_err(|e| PortError(format!("{}: {e}", path.display())))
    }
}

fn fingerprint(path: &Path) -> Result<Fingerprint, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(extension);
    }
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            stream,
            &FormatOptions {
                enable_gapless: true,
                ..Default::default()
            },
            &MetadataOptions::default(),
        )
        .map_err(|e| format!("unsupported audio: {e}"))?;
    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or("no audio track")?;
    let track_id = track.id;
    let params = track.codec_params.clone();
    let sample_rate = params.sample_rate.ok_or("unknown sample rate")?;
    let mut decoder = symphonia::default::get_codecs()
        .make(&params, &DecoderOptions::default())
        .map_err(|e| format!("unsupported codec: {e}"))?;

    let config = Configuration::preset_test2();
    let mut printer = rusty_chromaprint::Fingerprinter::new(&config);
    let mut channels = 0usize;
    let mut frames: u64 = 0;
    let wanted = MAX_SECONDS * u64::from(sample_rate);
    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(Error::ResetRequired) => break,
            Err(e) => return Err(e.to_string()),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(decoded) => decoded,
            // A damaged frame: skip it, like players do.
            Err(Error::DecodeError(_)) => continue,
            Err(e) => return Err(e.to_string()),
        };
        let spec = *decoded.spec();
        if channels == 0 {
            channels = spec.channels.count();
            printer
                .start(sample_rate, channels as u32)
                .map_err(|e| format!("{e:?}"))?;
        }
        let count = decoded.frames() as u64;
        if frames < wanted {
            let mut samples = SampleBuffer::<i16>::new(decoded.capacity() as u64, spec);
            samples.copy_interleaved_ref(decoded);
            let take = (wanted - frames).min(count) as usize * channels;
            printer.consume(&samples.samples()[..take]);
        } else if params.n_frames.is_some() {
            // The length is known: no need to decode the rest.
            break;
        }
        frames += count;
    }
    if channels == 0 {
        return Err("no audio".into());
    }
    printer.finish();
    let total = params.n_frames.unwrap_or(frames);
    let compressed = FingerprintCompressor::from(&config).compress(printer.fingerprint());
    Ok(Fingerprint {
        duration: u32::try_from(total / u64::from(sample_rate)).unwrap_or(u32::MAX),
        value: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(compressed),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 16-bit stereo WAV with `seconds` of a gliding tone over noise.
    fn wav(path: &Path, seconds: u32) {
        let rate = 44_100u32;
        let frames = rate * seconds;
        let mut data = Vec::with_capacity(frames as usize * 4);
        let mut noise = 12_345u32;
        for i in 0..frames {
            let t = i as f32 / rate as f32;
            let freq = 220.0 + 200.0 * (t * 0.7).sin();
            noise = noise.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let n = ((noise >> 16) as f32 / 65_535.0 - 0.5) * 0.1;
            let v = ((2.0 * std::f32::consts::PI * freq * t).sin() * 0.5 + n) * 30_000.0;
            let s = (v as i16).to_le_bytes();
            data.extend_from_slice(&s);
            data.extend_from_slice(&s);
        }
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&2u16.to_le_bytes()); // stereo
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * 4).to_le_bytes());
        out.extend_from_slice(&4u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&data);
        std::fs::write(path, out).unwrap();
    }

    #[test]
    fn fingerprints_a_wav_file_like_fpcalc() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.wav");
        wav(&path, 12);
        let print = ChromaprintFingerprinter.fingerprint(&path).unwrap();
        assert_eq!(print.duration, 12);
        // Algorithm 1 (`fpcalc` default) in the header, URL-safe Base64 without padding.
        assert!(print.value.starts_with("AQAA"), "{}", &print.value[..10]);
        assert!(print.value.len() > 100);
        assert!(!print.value.contains(['+', '/', '=']));
        // The same sound gives the same fingerprint.
        assert_eq!(ChromaprintFingerprinter.fingerprint(&path).unwrap(), print);
    }

    /// `MEDIASORT_FP_FILES=a.mp3|b.flac cargo test -- --ignored print_fingerprints --nocapture`
    #[test]
    #[ignore]
    fn print_fingerprints() {
        for file in std::env::var("MEDIASORT_FP_FILES")
            .unwrap_or_default()
            .split('|')
        {
            if let Ok(print) = ChromaprintFingerprinter.fingerprint(Path::new(file)) {
                println!("{file} {} {}", print.duration, print.value);
            }
        }
    }

    #[test]
    fn files_that_are_no_audio_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fake.mp3");
        std::fs::write(&path, b"not audio at all").unwrap();
        let err = ChromaprintFingerprinter.fingerprint(&path).unwrap_err();
        assert!(err.0.contains("fake.mp3"), "{err}");
        assert!(
            ChromaprintFingerprinter
                .fingerprint(&dir.path().join("missing.flac"))
                .is_err()
        );
    }
}
