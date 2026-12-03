//! Dictation for the private build: speech to text on this computer with
//! [whisper.cpp](https://github.com/ggml-org/whisper.cpp) (through `whisper-rs`).
//!
//! - [`Recorder`] captures the default microphone while you hold the dictation key or between
//!   two clicks of Dictate, at most [`MAX_SECONDS`]. Audio stays in memory and is dropped once
//!   transcribed; nothing is written to disk or sent anywhere.
//! - [`Transcriber`] turns it into text with a [`Model`] from the settings folder's `models`
//!   folder.
//! - [`Model::download`] fetches a model from the whisper.cpp project's Hugging Face page, only
//!   when you click Download, and keeps it only if its SHA-1 matches the published one.
//! - [`Settings`] (`dictation.json`): which model, and whether an AI tidies what you dictated
//!   (as tracked changes, done by the window).
//!
//! The web build has none of the audio or Whisper parts: [`AVAILABLE`] is false there.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Whether this build can dictate (not the web build).
pub const AVAILABLE: bool = cfg!(not(target_arch = "wasm32"));

/// The longest recording kept, in seconds; the rest is dropped.
pub const MAX_SECONDS: usize = 120;

/// Whisper's sample rate.
pub const RATE: u32 = 16_000;

#[derive(Debug)]
pub enum DictationError {
    NoMicrophone,
    Microphone(String),
    NoModel(Model),
    Model(String),
    Download(String),
    Cancelled,
    Unavailable,
}

impl std::fmt::Display for DictationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DictationError::NoMicrophone => write!(f, "no microphone was found"),
            DictationError::Microphone(e) => write!(f, "the microphone couldn't be used: {e}"),
            DictationError::NoModel(m) => write!(f, "the {} speech model isn't downloaded yet", m.label()),
            DictationError::Model(e) => write!(f, "the speech model couldn't be used: {e}"),
            DictationError::Download(e) => write!(f, "the speech model couldn't be downloaded: {e}"),
            DictationError::Cancelled => write!(f, "cancelled"),
            DictationError::Unavailable => write!(f, "dictation isn't available in the web version"),
        }
    }
}

impl std::error::Error for DictationError {}

/// A Whisper model for English.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Model {
    #[serde(rename = "tiny.en")]
    TinyEn,
    #[default]
    #[serde(rename = "base.en")]
    BaseEn,
    #[serde(rename = "small.en")]
    SmallEn,
}

impl Model {
    pub const ALL: [Model; 3] = [Model::TinyEn, Model::BaseEn, Model::SmallEn];

    pub fn key(self) -> &'static str {
        match self {
            Model::TinyEn => "tiny.en",
            Model::BaseEn => "base.en",
            Model::SmallEn => "small.en",
        }
    }

    pub fn from_key(key: &str) -> Option<Model> {
        Model::ALL.into_iter().find(|m| m.key() == key)
    }

    pub fn label(self) -> &'static str {
        match self {
            Model::TinyEn => "Tiny (English, fastest)",
            Model::BaseEn => "Base (English)",
            Model::SmallEn => "Small (English, most accurate)",
        }
    }

    pub fn file_name(self) -> String {
        format!("ggml-{}.bin", self.key())
    }

    /// Where whisper.cpp publishes it.
    pub fn url(self) -> String {
        format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{}", self.file_name())
    }

    /// Its size in megabytes, for the Download button.
    pub fn megabytes(self) -> u32 {
        match self {
            Model::TinyEn => 75,
            Model::BaseEn => 142,
            Model::SmallEn => 466,
        }
    }

    /// The SHA-1 whisper.cpp publishes for it: a download that doesn't match is thrown away.
    pub fn sha1(self) -> &'static str {
        match self {
            Model::TinyEn => "c78c86eb1a8faa21b369bcd33207cc90d64ae9df",
            Model::BaseEn => "137c40403d78fd54d454da0f9bd998f78703390c",
            Model::SmallEn => "db8a495a91d927739e50b3fc1cc4c6b8f6c2d022",
        }
    }

    /// `models/` in the settings folder.
    pub fn dir() -> Option<PathBuf> {
        wordcraft_control_key::settings_dir().map(|d| d.join("models"))
    }

    pub fn path(self) -> Option<PathBuf> {
        Self::dir().map(|d| d.join(self.file_name()))
    }

    /// The model file, when it is downloaded.
    pub fn installed(self) -> Option<PathBuf> {
        self.path().filter(|p| p.is_file())
    }

    /// Fetches the model into the models folder (blocking: run it on a worker thread).
    /// `progress` gets (bytes so far, bytes in all); `cancel` stops it. The file is written as
    /// `.part` and renamed only once its SHA-1 matches.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn download(self, progress: &mut dyn FnMut(u64, u64), cancel: &std::sync::atomic::AtomicBool) -> Result<PathBuf, DictationError> {
        use std::io::{Read, Write};
        use std::sync::atomic::Ordering;

        use sha1::{Digest, Sha1};

        let path = self.path().ok_or_else(|| DictationError::Download("there is no settings folder".into()))?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| DictationError::Download(e.to_string()))?;
        }
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_connect(Some(std::time::Duration::from_secs(20)))
            .timeout_recv_response(Some(std::time::Duration::from_secs(60)))
            .build()
            .into();
        let response = agent.get(&self.url()).call().map_err(|e| DictationError::Download(e.to_string()))?;
        let total = response.body().content_length().unwrap_or(u64::from(self.megabytes()) * 1_048_576);
        let limit = u64::from(self.megabytes() + 64) * 1_048_576;
        let mut reader = response.into_body().into_with_config().limit(limit).reader();
        let part = path.with_extension("bin.part");
        let mut file = std::fs::File::create(&part).map_err(|e| DictationError::Download(e.to_string()))?;
        let mut hash = Sha1::new();
        let mut buf = vec![0u8; 1 << 16];
        let mut got = 0u64;
        let result = loop {
            if cancel.load(Ordering::Relaxed) {
                break Err(DictationError::Cancelled);
            }
            match reader.read(&mut buf) {
                Ok(0) => break Ok(()),
                Ok(n) => {
                    hash.update(&buf[..n]);
                    if let Err(e) = file.write_all(&buf[..n]) {
                        break Err(DictationError::Download(e.to_string()));
                    }
                    got += n as u64;
                    progress(got, total.max(got));
                }
                Err(e) => break Err(DictationError::Download(e.to_string())),
            }
        };
        drop(file);
        let digest: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let result = result.and_then(|()| {
            if digest == self.sha1() { Ok(()) } else { Err(DictationError::Download("the file didn't match its published checksum".into())) }
        });
        match result {
            Ok(()) => {
                std::fs::rename(&part, &path).map_err(|e| DictationError::Download(e.to_string()))?;
                Ok(path)
            }
            Err(e) => {
                let _ = std::fs::remove_file(&part);
                Err(e)
            }
        }
    }

    /// Deletes the downloaded model.
    pub fn remove(self) -> std::io::Result<()> {
        match self.installed() {
            Some(p) => std::fs::remove_file(p),
            None => Ok(()),
        }
    }
}

/// Dictation's settings, in `dictation.json` in the settings folder.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub model: Model,
    /// After you dictate, an AI fixes punctuation, capitals, filler words and mis-hearings in
    /// what you said, as tracked changes.
    pub cleanup: bool,
}

impl Settings {
    pub fn file() -> Option<PathBuf> {
        wordcraft_control_key::settings_dir().map(|d| d.join("dictation.json"))
    }

    pub fn load() -> Self {
        Self::file().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::file().ok_or_else(|| std::io::Error::other("no settings folder"))?;
        self.save_to(&path)
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(&tmp, path)
    }
}

/// Interleaved samples at `rate` with `channels` channels as Whisper's 16 kHz mono (channels
/// averaged, linear resampling), at most [`MAX_SECONDS`] long.
pub fn to_whisper(samples: &[f32], channels: u16, rate: u32) -> Vec<f32> {
    let channels = usize::from(channels.max(1));
    let mono: Vec<f32> = samples.chunks(channels).map(|frame| frame.iter().sum::<f32>() / frame.len() as f32).collect();
    let mut out = if rate == RATE || rate == 0 || mono.len() < 2 {
        mono
    } else {
        let step = f64::from(rate) / f64::from(RATE);
        let n = (mono.len() as f64 / step).floor() as usize;
        (0..n)
            .map(|i| {
                let x = i as f64 * step;
                let k = x.floor() as usize;
                let t = (x - k as f64) as f32;
                let a = mono[k.min(mono.len() - 1)];
                let b = mono[(k + 1).min(mono.len() - 1)];
                a + (b - a) * t
            })
            .collect()
    };
    out.truncate(MAX_SECONDS * RATE as usize);
    out
}

/// Whisper's segments as one passage: the bracketed markers it adds for silence and noise
/// (`[BLANK_AUDIO]`, `(music)`, `*cough*`) removed, spaces tidied.
pub fn tidy(segments: &[String]) -> String {
    let joined = segments.join(" ");
    let mut out = String::with_capacity(joined.len());
    let mut depth = 0usize;
    for c in joined.chars() {
        match c {
            '[' | '(' | '*' if depth == 0 => depth += 1,
            ']' | ')' | '*' if depth > 0 => depth -= 1,
            _ if depth > 0 => {}
            _ => out.push(c),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The text to insert at the cursor: a space before it unless the cursor is at the start of a
/// paragraph or after a space or opening bracket.
pub fn joined_to(before_cursor: &str, text: &str) -> String {
    let needs_space = before_cursor.chars().last().is_some_and(|c| !c.is_whitespace() && !"([{“‘\"'".contains(c));
    if needs_space && !text.is_empty() { format!(" {text}") } else { text.to_string() }
}

#[cfg(not(target_arch = "wasm32"))]
mod desktop {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc::{Sender, channel, sync_channel};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;

    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

    use super::{DictationError, MAX_SECONDS, tidy, to_whisper};

    /// A recording in progress: the microphone stream lives on its own thread (macOS streams can't
    /// move between threads) until [`Recorder::stop`].
    pub struct Recorder {
        stop: Sender<()>,
        thread: Option<JoinHandle<()>>,
        samples: Arc<Mutex<Vec<f32>>>,
        level: Arc<AtomicU32>,
        channels: u16,
        rate: u32,
    }

    impl Recorder {
        /// Starts recording from the default microphone.
        pub fn start() -> Result<Recorder, DictationError> {
            let samples = Arc::new(Mutex::new(Vec::new()));
            let level = Arc::new(AtomicU32::new(0));
            let (stop, stopped) = channel::<()>();
            let (ready_tx, ready) = sync_channel::<Result<(u16, u32), DictationError>>(1);
            let (buf, meter) = (samples.clone(), level.clone());
            let thread = std::thread::Builder::new()
                .name("wordcraft-dictation-mic".into())
                .spawn(move || {
                    let host = cpal::default_host();
                    let Some(device) = host.default_input_device() else {
                        let _ = ready_tx.send(Err(DictationError::NoMicrophone));
                        return;
                    };
                    let config = match device.default_input_config() {
                        Ok(c) => c,
                        Err(e) => {
                            let _ = ready_tx.send(Err(DictationError::Microphone(e.to_string())));
                            return;
                        }
                    };
                    let (channels, rate) = (config.channels(), config.sample_rate());
                    let cap = MAX_SECONDS * rate as usize * usize::from(channels.max(1));
                    let push = move |data: &[f32]| {
                        let peak = data.iter().fold(0f32, |m, s| m.max(s.abs()));
                        meter.store(peak.to_bits(), Ordering::Relaxed);
                        if let Ok(mut b) = buf.lock()
                            && b.len() < cap
                        {
                            let room = cap - b.len();
                            b.extend_from_slice(&data[..data.len().min(room)]);
                        }
                    };
                    let err = |_e: cpal::Error| {};
                    let stream = match config.sample_format() {
                        cpal::SampleFormat::F32 => device.build_input_stream::<f32, _, _>(config.config(), move |d, _| push(d), err, None),
                        cpal::SampleFormat::I16 => device.build_input_stream::<i16, _, _>(
                            config.config(),
                            move |d, _| push(&d.iter().map(|s| f32::from(*s) / 32768.0).collect::<Vec<_>>()),
                            err,
                            None,
                        ),
                        cpal::SampleFormat::I32 => device.build_input_stream::<i32, _, _>(
                            config.config(),
                            move |d, _| push(&d.iter().map(|s| *s as f32 / 2_147_483_648.0).collect::<Vec<_>>()),
                            err,
                            None,
                        ),
                        cpal::SampleFormat::U16 => device.build_input_stream::<u16, _, _>(
                            config.config(),
                            move |d, _| push(&d.iter().map(|s| (f32::from(*s) - 32768.0) / 32768.0).collect::<Vec<_>>()),
                            err,
                            None,
                        ),
                        other => {
                            let _ = ready_tx.send(Err(DictationError::Microphone(format!("unsupported sample format {other:?}"))));
                            return;
                        }
                    };
                    let stream = match stream.and_then(|s| s.play().map(|()| s)) {
                        Ok(s) => s,
                        Err(e) => {
                            let _ = ready_tx.send(Err(DictationError::Microphone(e.to_string())));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok((channels, rate)));
                    // Hold the stream until told to stop (or the recorder is dropped).
                    let _ = stopped.recv();
                    drop(stream);
                })
                .map_err(|e| DictationError::Microphone(e.to_string()))?;
            let (channels, rate) = ready.recv().map_err(|_| DictationError::Microphone("the microphone thread stopped".into()))??;
            Ok(Recorder { stop, thread: Some(thread), samples, level, channels, rate })
        }

        /// The loudest recent sample, 0 to 1, for a level meter.
        pub fn level(&self) -> f32 {
            f32::from_bits(self.level.load(Ordering::Relaxed)).clamp(0.0, 1.0)
        }

        /// Stops and returns the audio as Whisper takes it (16 kHz mono).
        pub fn stop(mut self) -> Vec<f32> {
            let _ = self.stop.send(());
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
            let raw = std::mem::take(&mut *self.samples.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
            to_whisper(&raw, self.channels, self.rate)
        }
    }

    impl Drop for Recorder {
        fn drop(&mut self) {
            let _ = self.stop.send(());
        }
    }

    /// A loaded Whisper model.
    pub struct Transcriber {
        ctx: WhisperContext,
    }

    impl Transcriber {
        /// Loads a model file (takes a moment: keep the transcriber for the next dictation).
        pub fn load(path: &std::path::Path) -> Result<Transcriber, DictationError> {
            // whisper.cpp's own messages go nowhere: they could include what was heard.
            whisper_rs::install_logging_hooks();
            let ctx = WhisperContext::new_with_params(path, WhisperContextParameters::default()).map_err(|e| DictationError::Model(e.to_string()))?;
            Ok(Transcriber { ctx })
        }

        /// English text for 16 kHz mono `audio`; `prompt` (the words before the cursor) helps with
        /// names and spelling. Blocking: run it on a worker thread.
        pub fn transcribe(&self, audio: &[f32], prompt: Option<&str>) -> Result<String, DictationError> {
            // Under a quarter of a second is a slip of the key.
            if audio.len() < super::RATE as usize / 4 {
                return Ok(String::new());
            }
            let mut state = self.ctx.create_state().map_err(|e| DictationError::Model(e.to_string()))?;
            let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
            params.set_language(Some("en"));
            params.set_print_progress(false);
            params.set_print_realtime(false);
            params.set_print_special(false);
            params.set_print_timestamps(false);
            params.set_suppress_blank(true);
            params.set_no_context(true);
            let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
            params.set_n_threads(threads as i32);
            if let Some(p) = prompt.filter(|p| !p.trim().is_empty()) {
                params.set_initial_prompt(p);
            }
            state.full(params, audio).map_err(|e| DictationError::Model(e.to_string()))?;
            let segments: Vec<String> = state.as_iter().map(|s| s.to_str_lossy().map(|t| t.into_owned()).unwrap_or_default()).collect();
            Ok(tidy(&segments))
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use desktop::{Recorder, Transcriber};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_becomes_16k_mono_and_is_capped() {
        // Stereo 48 kHz: three times the frames of 16 kHz.
        let stereo: Vec<f32> = (0..4800).flat_map(|i| [i as f32, i as f32 + 2.0]).collect();
        let out = to_whisper(&stereo, 2, 48_000);
        assert_eq!(out.len(), 1600);
        assert_eq!(out[1], 4.0, "channels averaged, every third frame");
        let long = vec![0.0f32; (MAX_SECONDS + 5) * RATE as usize];
        assert_eq!(to_whisper(&long, 1, RATE).len(), MAX_SECONDS * RATE as usize);
    }

    #[test]
    fn markers_and_spaces_are_tidied() {
        let s = vec![" Hello there.".to_string(), "[BLANK_AUDIO]".to_string(), " (music) It works. ".to_string()];
        assert_eq!(tidy(&s), "Hello there. It works.");
        assert_eq!(tidy(&["[BLANK_AUDIO]".to_string()]), "");
    }

    #[test]
    fn a_space_goes_before_dictation_only_after_a_word() {
        assert_eq!(joined_to("The end", "More."), " More.");
        assert_eq!(joined_to("The end ", "More."), "More.");
        assert_eq!(joined_to("", "More."), "More.");
        assert_eq!(joined_to("(", "aside"), "aside");
    }

    #[test]
    fn models_and_settings() {
        assert_eq!(Model::from_key("base.en"), Some(Model::BaseEn));
        assert_eq!(Model::BaseEn.url(), "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.en.bin");
        let dir = std::env::temp_dir().join(format!("wc-dictation-{}", std::process::id()));
        let path = dir.join("dictation.json");
        let s = Settings { model: Model::TinyEn, cleanup: true };
        s.save_to(&path).unwrap();
        let back: Settings = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back, s);
        assert!(std::fs::read_to_string(&path).unwrap().contains("\"tiny.en\""));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Real speech through the real model: run with WORDCRAFT_TEST_SPEECH set to a 16 kHz mono
    /// 16-bit WAV (`say -o hello.wav --data-format=LEI16@16000 "…"`) and the base.en model
    /// downloaded.
    #[test]
    #[ignore = "needs a speech recording and a downloaded model"]
    fn real_speech_is_transcribed() {
        let wav = std::env::var("WORDCRAFT_TEST_SPEECH").expect("WORDCRAFT_TEST_SPEECH");
        let bytes = std::fs::read(wav).unwrap();
        // The data chunk: 16-bit little-endian samples after "data" and its length.
        let at = bytes.windows(4).position(|w| w == b"data").expect("a data chunk") + 8;
        let samples: Vec<f32> = bytes[at..].as_chunks::<2>().0.iter().map(|c| f32::from(i16::from_le_bytes(*c)) / 32768.0).collect();
        let model = Model::BaseEn.installed().expect("the base.en model");
        let t = Transcriber::load(&model).unwrap();
        let text = t.transcribe(&samples, None).unwrap();
        println!("heard: {text}");
        let lower = text.to_lowercase();
        assert!(lower.contains("quarterly") && lower.contains("report"), "{text}");
    }
}
