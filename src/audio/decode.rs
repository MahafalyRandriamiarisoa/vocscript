//! Décodage de fichiers audio/vidéo vers du PCM 16 kHz.
//!
//! Symphonia (pur Rust) gère WAV, AIFF, CAF, MP3, FLAC, OGG/Vorbis, M4A/MP4/MOV (AAC, ALAC), MKV.
//! Pour le reste (Opus, WebM/Opus, AMR, WMA...), repli automatique sur `ffmpeg` s'il est installé.

use super::SAMPLE_RATE;
use super::resample::Resampler;
use anyhow::{Context, Result, anyhow, bail};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;

pub const MEDIA_EXTENSIONS: &[&str] = &[
    "wav", "wave", "mp3", "m4a", "mp4", "m4v", "mov", "aac", "flac", "ogg", "oga", "opus", "webm", "mkv", "aif",
    "aiff", "caf", "wma", "amr", "3gp", "avi", "mpeg", "mpg", "mka",
];

pub fn is_media_file(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| MEDIA_EXTENSIONS.contains(&e.to_lowercase().as_str()))
        .unwrap_or(false)
}

/// Audio décodé à 16 kHz : un vecteur par canal conservé (1 = mono mixé).
#[allow(dead_code)] // métadonnées de la source, utiles au diagnostic
pub struct Decoded {
    pub channels: Vec<Vec<f32>>,
    pub source_rate: u32,
    pub source_channels: usize,
    pub decoder: &'static str,
}

impl Decoded {
    pub fn mono(&self) -> Vec<f32> {
        mix_down(&self.channels)
    }
    pub fn duration_s(&self) -> f64 {
        self.channels.first().map(|c| c.len()).unwrap_or(0) as f64 / SAMPLE_RATE as f64
    }
}

pub fn mix_down(chs: &[Vec<f32>]) -> Vec<f32> {
    match chs.len() {
        0 => vec![],
        1 => chs[0].clone(),
        n => {
            let len = chs.iter().map(|c| c.len()).min().unwrap_or(0);
            (0..len).map(|i| chs.iter().map(|c| c[i]).sum::<f32>() / n as f32).collect()
        }
    }
}

/// Décode un fichier. `keep_channels` : conserve chaque canal (pour l'attribution par canal).
pub fn decode_file(path: &Path, keep_channels: bool) -> Result<Decoded> {
    match decode_symphonia(path, keep_channels) {
        Ok(d) if d.channels.first().map(|c| !c.is_empty()).unwrap_or(false) => Ok(d),
        Ok(_) => decode_ffmpeg(path, keep_channels).context("symphonia n'a produit aucun échantillon"),
        Err(e) => decode_ffmpeg(path, keep_channels)
            .map_err(|fe| anyhow!("décodage impossible de {} : {e} ; ffmpeg : {fe}", path.display())),
    }
}

fn decode_symphonia(path: &Path, keep_channels: bool) -> Result<Decoded> {
    let file = std::fs::File::open(path).with_context(|| format!("ouverture de {}", path.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut format =
        symphonia::default::get_probe().probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())?;
    let track = format
        .default_track(TrackType::Audio)
        .or_else(|| format.first_track_known_codec(TrackType::Audio))
        .ok_or_else(|| anyhow!("aucune piste audio"))?;
    let track_id = track.id;
    let params = match &track.codec_params {
        Some(CodecParameters::Audio(p)) => p.clone(),
        _ => bail!("paramètres de codec audio absents"),
    };
    let mut decoder = symphonia::default::get_codecs().make_audio_decoder(&params, &AudioDecoderOptions::default())?;

    let mut rate = params.sample_rate.unwrap_or(0);
    let mut n_ch = params.channels.as_ref().map(|c| c.count()).unwrap_or(0);
    let mut resamplers: Vec<Resampler> = Vec::new();
    let mut outs: Vec<Vec<f32>> = Vec::new();
    let mut interleaved: Vec<f32> = Vec::new();
    let mut scratch: Vec<f32> = Vec::new();

    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SymError::ResetRequired) => break,
            Err(e) => return Err(e.into()),
        };
        if packet.track_id != track_id {
            continue;
        }
        let buf = match decoder.decode(&packet) {
            Ok(b) => b,
            Err(SymError::DecodeError(_)) => continue, // paquet corrompu : on continue
            Err(e) => return Err(e.into()),
        };
        if resamplers.is_empty() {
            let spec = buf.spec();
            rate = spec.rate();
            n_ch = spec.channels().count().max(1);
            let kept = if keep_channels { n_ch } else { 1 };
            resamplers = (0..kept).map(|_| Resampler::new(rate, SAMPLE_RATE)).collect();
            outs = vec![Vec::new(); kept];
        }
        interleaved.clear();
        buf.copy_to_vec_interleaved::<f32>(&mut interleaved);
        let ch = n_ch.max(1);
        if keep_channels {
            for c in 0..ch.min(resamplers.len()) {
                scratch.clear();
                scratch.extend(interleaved.iter().skip(c).step_by(ch));
                resamplers[c].push(&scratch, &mut outs[c]);
            }
        } else {
            scratch.clear();
            scratch.extend(interleaved.chunks_exact(ch).map(|f| f.iter().sum::<f32>() / ch as f32));
            resamplers[0].push(&scratch, &mut outs[0]);
        }
    }
    for (r, o) in resamplers.iter_mut().zip(outs.iter_mut()) {
        r.finish(o);
    }
    Ok(Decoded { channels: outs, source_rate: rate, source_channels: n_ch, decoder: "symphonia" })
}

pub fn ffmpeg_available() -> bool {
    Command::new("ffmpeg").arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok()
}

fn decode_ffmpeg(path: &Path, keep_channels: bool) -> Result<Decoded> {
    if !ffmpeg_available() {
        bail!("format non pris en charge nativement et ffmpeg introuvable (brew install ffmpeg)");
    }
    // Nombre de canaux d'origine (utile pour keep_channels).
    let src_ch = if keep_channels { probe_channels_ffmpeg(path).unwrap_or(1).clamp(1, 8) } else { 1 };
    let mut child = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(path)
        .args(["-vn", "-f", "f32le", "-acodec", "pcm_f32le", "-ar", &SAMPLE_RATE.to_string(), "-ac"])
        .arg(src_ch.to_string())
        .arg("-")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("lancement de ffmpeg")?;
    let mut bytes = Vec::new();
    child.stdout.take().unwrap().read_to_end(&mut bytes)?;
    let mut err = String::new();
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut err);
    }
    let status = child.wait()?;
    if !status.success() {
        bail!("ffmpeg a échoué : {}", err.trim());
    }
    let samples: Vec<f32> = bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
    let channels = if src_ch == 1 {
        vec![samples]
    } else {
        (0..src_ch).map(|c| samples.iter().skip(c).step_by(src_ch).copied().collect()).collect()
    };
    Ok(Decoded { channels, source_rate: 0, source_channels: src_ch, decoder: "ffmpeg" })
}

fn probe_channels_ffmpeg(path: &Path) -> Option<usize> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "a:0", "-show_entries", "stream=channels", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}
