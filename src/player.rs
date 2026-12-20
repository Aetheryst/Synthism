use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use rodio::cpal::{FromSample, Sample as CpalSample};
use rodio::source::SeekError;
use rodio::{OutputStream, OutputStreamHandle, Sink, Source};
use crate::db::Track;

/// Centre frequencies of the five equalizer bands, in Hz.
pub const EQ_FREQUENCIES: [f32; 5] = [60.0, 230.0, 910.0, 3_600.0, 14_000.0];
pub const EQ_BAND_LABELS: [&str; 5] = ["60", "230", "910", "3.6k", "14k"];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EqConfig {
    pub enabled: bool,
    pub gains: [f32; 5],
}

impl Default for EqConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            gains: [0.0; 5],
        }
    }
}


/// One entry in the playback queue.
#[derive(Debug, Clone)]
pub struct QueueItem {
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub display: String,
    pub path: PathBuf,
    pub duration: Duration,
}

impl From<&Track> for QueueItem {
    fn from(track: &Track) -> Self {
        Self {
            id: track.id,
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            display: format!("{} - {}", track.title, track.artist),
            path: track.path.clone(),
            duration: Duration::from_millis(track.duration_ms),
        }
    }
}

/// How the queue behaves when the last track ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepeatMode {
    #[default]
    Off,
    /// Wrap back to the first track after the last one.
    All,
    /// Replay the current track forever.
    One,
}

impl RepeatMode {
    pub fn cycle(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::All => "all",
            Self::One => "one",
        }
    }
}

pub enum Cmd {
    Load { items: Vec<QueueItem>, start: usize },
    Toggle,
    Play,
    Pause,
    ToggleShuffle,
    CycleRepeat,
    SetRepeat(RepeatMode),
    Next,
    Prev,
    Stop,
    Volume(f32),
    Seek(Duration),
    /// Switch the audio output. `None` selects the system default.
    SetOutput(Option<String>),
    SetEq(EqConfig),
    Status(Sender<Status>),
    Queue(Sender<Vec<QueueItem>>),
    Shutdown,
}

#[derive(Debug, Clone)]
pub struct Status {
    pub current: Option<QueueItem>,
    pub index: usize,
    pub total: usize,
    pub paused: bool,
    pub volume: f32,
    pub elapsed: Duration,
    pub finished: bool,
    pub repeat: RepeatMode,
    pub shuffle: bool,
    /// The most recent file that could not be played, if any.
    pub error: Option<String>,
}

/// Handle to the audio thread. Dropping it stops playback.
pub struct Player {
    tx: Sender<Cmd>,
}

impl Player {
    pub fn spawn() -> Result<Self> {
        Self::spawn_with(None, EqConfig::default())
    }

    /// Starts the audio thread on a specific device (or the system default)
    /// with the given equalizer state.
    pub fn spawn_with(output: Option<String>, eq: EqConfig) -> Result<Self> {
        let (tx, rx) = channel();
        let (ready_tx, ready_rx) = channel::<Result<(), String>>();

        std::thread::Builder::new()
            .name("synthism-audio".into())
            .spawn(move || match Engine::new(rx, output, eq) {
                Ok(mut engine) => {
                    let _ = ready_tx.send(Ok(()));
                    engine.run();
                }
                Err(err) => {
                    let _ = ready_tx.send(Err(format!("{err:#}")));
                }
            })
            .context("could not start the audio thread")?;

        match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => Ok(Self { tx }),
            Ok(Err(err)) => Err(anyhow!(err)),
            Err(_) => Err(anyhow!("the audio thread did not start")),
        }
    }

    pub fn send(&self, cmd: Cmd) -> Result<()> {
        self.tx
            .send(cmd)
            .map_err(|_| anyhow!("the audio thread is not running"))
    }

    pub fn load(&self, items: Vec<QueueItem>) -> Result<usize> {
        self.load_at(items, 0)
    }

    pub fn load_at(&self, items: Vec<QueueItem>, start: usize) -> Result<usize> {
        let count = items.len();
        self.send(Cmd::Load { items, start })?;
        Ok(count)
    }

    pub fn status(&self) -> Result<Status> {
        let (tx, rx) = channel();
        self.send(Cmd::Status(tx))?;
        rx.recv_timeout(Duration::from_secs(2))
            .map_err(|_| anyhow!("the audio thread did not answer"))
    }

    pub fn queue(&self) -> Result<Vec<QueueItem>> {
        let (tx, rx) = channel();
        self.send(Cmd::Queue(tx))?;
        rx.recv_timeout(Duration::from_secs(2))
            .map_err(|_| anyhow!("the audio thread did not answer"))
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Shutdown);
    }
}

struct PendingSeek {
    position: Duration,
    at: Instant,
    tries: u8,
}

struct Engine {
    sink: Option<Sink>,
    handle: OutputStreamHandle,
    _stream: OutputStream,
    output: Option<String>,
    eq: Arc<EqState>,
    pending_seek: Option<PendingSeek>,
    queue: Vec<QueueItem>,
    index: usize,
    volume: f32,
    started: Instant,
    finished: bool,
    repeat: RepeatMode,
    shuffle: bool,
    last_error: Option<String>,
    rx: Receiver<Cmd>,
}

impl Engine {
    fn new(rx: Receiver<Cmd>, output: Option<String>, eq: EqConfig) -> Result<Self> {
        let (stream, handle) = build_stream(output.as_deref())?;
        Ok(Self {
            sink: None,
            handle,
            _stream: stream,
            output,
            eq: Arc::new(EqState::new(eq)),
            pending_seek: None,
            queue: Vec::new(),
            index: 0,
            volume: 0.8,
            started: Instant::now(),
            finished: true,
            repeat: RepeatMode::Off,
            shuffle: false,
            last_error: None,
            rx,
        })
    }

    fn run(&mut self) {
        loop {
            match self.rx.recv_timeout(Duration::from_millis(250)) {
                Ok(Cmd::Shutdown) => break,
                Ok(cmd) => self.handle(cmd),
                Err(RecvTimeoutError::Timeout) => self.tick(),
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Load { items, start } => {
                self.queue = items;
                self.index = start.min(self.queue.len().saturating_sub(1));
                self.finished = self.queue.is_empty();
                self.play_current();
            }
            Cmd::Toggle => {
                if let Some(sink) = &self.sink {
                    if sink.is_paused() {
                        sink.play();
                    } else {
                        sink.pause();
                    }
                } else if !self.queue.is_empty() {
                    if self.finished {
                        self.index = 0;
                    }
                    self.play_current();
                }
            }
            Cmd::Play => {
                if let Some(sink) = &self.sink {
                    sink.play();
                } else if !self.queue.is_empty() {
                    if self.finished {
                        self.index = 0;
                    }
                    self.play_current();
                }
            }
            Cmd::Pause => {
                if let Some(sink) = &self.sink {
                    sink.pause();
                }
            }
            Cmd::ToggleShuffle => self.shuffle = !self.shuffle,
            Cmd::CycleRepeat => self.repeat = self.repeat.cycle(),
            Cmd::SetRepeat(mode) => self.repeat = mode,
            Cmd::Next => self.advance(false),
            Cmd::Prev => self.previous(),
            Cmd::Stop => {
                self.sink = None;
                self.pending_seek = None;
                self.queue.clear();
                self.index = 0;
                self.finished = true;
            }
            Cmd::Volume(volume) => {
                self.volume = volume.clamp(0.0, 1.0);
                if let Some(sink) = &self.sink {
                    sink.set_volume(self.volume);
                }
            }
            Cmd::Seek(position) => {
                if let Some(sink) = &self.sink {
                    if sink.try_seek(position).is_err() {
                        self.pending_seek = Some(PendingSeek {
                            position,
                            at: Instant::now(),
                            tries: 0,
                        });
                    } else {
                        self.pending_seek = None;
                    }
                }
            }
            Cmd::SetOutput(device) => self.set_output(device),
            Cmd::SetEq(config) => self.eq.set(config),
            Cmd::Status(reply) => {
                let _ = reply.send(self.status());
            }
            Cmd::Queue(reply) => {
                let _ = reply.send(self.queue.clone());
            }
            Cmd::Shutdown => {}
        }
    }

    fn tick(&mut self) {
        self.apply_pending_seek();
        if self.finished {
            return;
        }
        let Some(sink) = &self.sink else {
            return;
        };
        if sink.is_paused() {
            return;
        }
        // Guard against the moment right after appending, when the sink can
        // briefly report empty before it has pulled its first samples.
        if sink.empty() && self.started.elapsed() > Duration::from_millis(250) {
            self.advance(true);
        }
    }

    /// After rebuilding the output stream the new sink cannot seek until it has
    /// pulled its first samples, so remember the old position and retry.
    fn apply_pending_seek(&mut self) {
        let Some(mut pending) = self.pending_seek.take() else {
            return;
        };
        if pending.at.elapsed() < Duration::from_millis(120) {
            self.pending_seek = Some(pending);
            return;
        }
        let done = match &self.sink {
            Some(sink) => match sink.try_seek(pending.position) {
                Ok(()) => true,
                Err(_) => {
                    pending.tries += 1;
                    pending.at = Instant::now();
                    pending.tries >= 4
                }
            },
            None => true,
        };
        if !done {
            self.pending_seek = Some(pending);
        }
    }

    fn set_output(&mut self, device: Option<String>) {
        if self.output == device {
            return;
        }
        let was_paused = self
            .sink
            .as_ref()
            .map(|sink| sink.is_paused())
            .unwrap_or(true);
        let elapsed = self.elapsed();
        let had_track = self.sink.is_some();

        match build_stream(device.as_deref()) {
            Ok((stream, handle)) => {
                self.sink = None;
                self._stream = stream;
                self.handle = handle;
                self.output = device;
                if had_track && !self.queue.is_empty() {
                    self.play_current();
                    if let Some(sink) = &self.sink {
                        if was_paused {
                            sink.pause();
                        }
                    }
                    if elapsed > Duration::from_millis(200) {
                        self.pending_seek = Some(PendingSeek {
                            position: elapsed,
                            at: Instant::now(),
                            tries: 0,
                        });
                    }
                }
            }
            Err(err) => {
                self.last_error = Some(format!("Audio output: {err:#}"));
            }
        }
    }

    /// Moves to the next track. `automatic` is true when a track ended by
    /// itself, which is the only case where repeat-one replays the same track.
    fn advance(&mut self, automatic: bool) {
        if automatic && self.repeat == RepeatMode::One {
            self.play_current();
            return;
        }

        let next = if self.shuffle && self.queue.len() > 1 {
            use rand::Rng as _;
            let mut rng = rand::thread_rng();
            let mut pick = rng.gen_range(0..self.queue.len());
            if pick == self.index {
                pick = (pick + 1 + rng.gen_range(0..self.queue.len() - 1)) % self.queue.len();
            }
            Some(pick)
        } else {
            next_index(self.index, self.queue.len(), self.repeat)
        };

        match next {
            Some(index) => {
                self.index = index;
                self.play_current();
            }
            None => {
                self.index = self.queue.len();
                self.sink = None;
                self.finished = true;
            }
        }
    }

    fn previous(&mut self) {
        if self.queue.is_empty() {
            return;
        }

        let index = self.index.min(self.queue.len() - 1);
        let next = if !self.finished && self.elapsed() > Duration::from_secs(3) {
            // Restart the current track, like most players do.
            index
        } else if index > 0 {
            index - 1
        } else if self.repeat != RepeatMode::Off && self.queue.len() > 1 {
            self.queue.len() - 1
        } else {
            0
        };

        self.index = next;
        self.play_current();
    }

    fn play_current(&mut self) {
        self.sink = None;
        self.pending_seek = None;
        if self.queue.is_empty() {
            self.finished = true;
            return;
        }
        while self.index < self.queue.len() {
            let item = &self.queue[self.index];
            match open_sink(&self.handle, &item.path, self.volume, &self.eq) {
                Ok(sink) => {
                    self.sink = Some(sink);
                    self.started = Instant::now();
                    self.finished = false;
                    return;
                }
                Err(err) => {
                    // The GUI has no console, so remember the failure and let
                    // the caller surface it instead of writing to stderr.
                    self.last_error = Some(format!("{}: {err}", item.display));
                    self.index += 1;
                }
            }
        }
        self.finished = true;
    }

    fn elapsed(&self) -> Duration {
        self.sink
            .as_ref()
            .map(|sink| sink.get_pos())
            .unwrap_or_default()
    }

    fn status(&self) -> Status {
        Status {
            current: self.queue.get(self.index).cloned(),
            index: self.index,
            total: self.queue.len(),
            paused: self
                .sink
                .as_ref()
                .map(|sink| sink.is_paused() || sink.empty())
                .unwrap_or(true),
            volume: self.volume,
            elapsed: self.elapsed(),
            finished: self.finished,
            repeat: self.repeat,
            shuffle: self.shuffle,
            error: self.last_error.clone(),
        }
    }
}

fn next_index(index: usize, total: usize, repeat: RepeatMode) -> Option<usize> {
    if total == 0 {
        None
    } else if index + 1 < total {
        Some(index + 1)
    } else if repeat != RepeatMode::Off {
        Some(0)
    } else {
        None
    }
}

/// Names of the available output devices, for the settings picker.
pub fn output_devices() -> Vec<String> {
    use rodio::cpal::traits::HostTrait;
    use rodio::DeviceTrait;

    let host = rodio::cpal::default_host();
    match host.output_devices() {
        Ok(devices) => devices.filter_map(|device| device.name().ok()).collect(),
        Err(_) => Vec::new(),
    }
}

fn build_stream(device: Option<&str>) -> Result<(OutputStream, OutputStreamHandle)> {
    use rodio::cpal::traits::HostTrait;
    use rodio::DeviceTrait;

    match device {
        Some(name) => {
            let host = rodio::cpal::default_host();
            let devices = host
                .output_devices()
                .map_err(|err| anyhow!("cannot list output devices: {err}"))?;
            let found = devices
                .into_iter()
                .find(|device| device.name().ok().as_deref() == Some(name))
                .ok_or_else(|| anyhow!("\"{name}\" is not connected"))?;
            OutputStream::try_from_device(&found)
                .map_err(|err| anyhow!("cannot open \"{name}\": {err}"))
        }
        None => OutputStream::try_default().map_err(|err| {
            anyhow!("no audio output device is available ({err})")
        }),
    }
}

fn open_sink(
    handle: &OutputStreamHandle,
    path: &PathBuf,
    volume: f32,
    eq: &Arc<EqState>,
) -> Result<Sink> {
    let decoder = FileDecoder::open(path)?;
    let sink = Sink::try_new(handle).context("cannot create an audio sink")?;
    sink.set_volume(volume);
    sink.append(EqSource::new(decoder, eq.clone()));
    Ok(sink)
}

const MAX_DECODE_RETRIES: usize = 3;

/// Symphonia decoder over a real file. Unlike rodio's `Decoder` wrapper
/// (whose source reports no byte length), this exposes the file size so FLAC
/// and other formats can seek reliably.
struct FileDecoder {
    decoder: Box<dyn symphonia::core::codecs::Decoder>,
    current_frame_offset: usize,
    format: Box<dyn symphonia::core::formats::FormatReader>,
    total_duration: Option<symphonia::core::units::Time>,
    buffer: symphonia::core::audio::SampleBuffer<i16>,
    spec: symphonia::core::audio::SignalSpec,
}

impl FileDecoder {
    fn open(path: &PathBuf) -> Result<Self> {
        use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
        use symphonia::core::formats::FormatOptions;
        use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
        use symphonia::core::meta::MetadataOptions;
        use symphonia::core::probe::Hint;

        let total_duration: Option<symphonia::core::units::Time>;
        let file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        let mss = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|ext| ext.to_str()) {
            hint.with_extension(ext);
        }
        let format_opts = FormatOptions {
            enable_gapless: true,
            ..Default::default()
        };
        let mut probed = symphonia::default::get_probe()
            .format(&hint, mss, &format_opts, &MetadataOptions::default())
            .map_err(|err| anyhow!("cannot decode this file: {err}"))?;

        let track_id = {
            let default_track = probed
                .format
                .default_track()
                .ok_or_else(|| anyhow!("cannot decode this file: no audio track"))?;
            total_duration = default_track
                .codec_params
                .time_base
                .zip(default_track.codec_params.n_frames)
                .map(|(base, frames)| base.calc_time(frames));
            let supported = probed
                .format
                .tracks()
                .iter()
                .find(|track| track.codec_params.codec != CODEC_TYPE_NULL)
                .ok_or_else(|| anyhow!("cannot decode this file: no supported audio track"))?;
            supported.id
        };
        let track = probed
            .format
            .tracks()
            .iter()
            .find(|track| track.id == track_id)
            .unwrap();
        let mut decoder = symphonia::default::get_codecs()
            .make(&track.codec_params, &DecoderOptions::default())
            .map_err(|err| anyhow!("cannot decode this file: {err}"))?;

        let mut decode_errors = 0usize;
        let decoded = loop {
            let packet = match probed.format.next_packet() {
                Ok(packet) => packet,
                Err(symphonia::core::errors::Error::IoError(_)) => break decoder.last_decoded(),
                Err(err) => return Err(anyhow!("cannot decode this file: {err}")),
            };
            if packet.track_id() != track_id {
                continue;
            }
            match decoder.decode(&packet) {
                Ok(decoded) => break decoded,
                Err(symphonia::core::errors::Error::DecodeError(_)) => {
                    decode_errors += 1;
                    if decode_errors > MAX_DECODE_RETRIES {
                        return Err(anyhow!("cannot decode this file: too many decode errors"));
                    }
                    continue;
                }
                Err(err) => return Err(anyhow!("cannot decode this file: {err}")),
            }
        };

        let spec = decoded.spec().to_owned();
        let buffer = Self::buffer_for(decoded, &spec);
        let probe_reader = probed.format;
        Ok(Self {
            decoder,
            current_frame_offset: 0,
            format: probe_reader,
            total_duration,
            buffer,
            spec,
        })
    }

    fn buffer_for(
        decoded: symphonia::core::audio::AudioBufferRef<'_>,
        spec: &symphonia::core::audio::SignalSpec,
    ) -> symphonia::core::audio::SampleBuffer<i16> {
        use symphonia::core::audio::SampleBuffer;
        use symphonia::core::units::Duration as SymphoniaDuration;

        let duration = SymphoniaDuration::from(decoded.capacity() as u64);
        let mut buffer = SampleBuffer::<i16>::new(duration, *spec);
        buffer.copy_interleaved_ref(decoded);
        buffer
    }

    fn refine_position(
        &mut self,
        seek_res: symphonia::core::formats::SeekedTo,
    ) -> std::result::Result<(), SymphoniaUnderlyingError> {
        let mut samples_to_pass = seek_res.required_ts - seek_res.actual_ts;
        let packet = loop {
            let candidate = self.format.next_packet()?;
            if candidate.dur() > samples_to_pass {
                break candidate;
            }
            samples_to_pass -= candidate.dur();
        };

        let mut decoded = self.decoder.decode(&packet);
        for _ in 0..MAX_DECODE_RETRIES {
            if decoded.is_err() {
                let packet = self.format.next_packet()?;
                decoded = self.decoder.decode(&packet);
            }
        }
        let decoded = decoded?;
        decoded.spec().clone_into(&mut self.spec);
        self.buffer = Self::buffer_for(decoded, &self.spec);
        self.current_frame_offset = samples_to_pass as usize * self.channels() as usize;
        Ok(())
    }
}

type SymphoniaUnderlyingError = symphonia::core::errors::Error;

fn time_to_duration(time: symphonia::core::units::Time) -> Duration {
    let nanos = (time.frac.clamp(0.0, 1.0) * 1_000_000_000.0) as u32;
    Duration::new(time.seconds, nanos)
}

fn skip_back_a_tiny_bit(mut time: symphonia::core::units::Time) -> symphonia::core::units::Time {
    time.frac -= 0.0001;
    if time.frac < 0.0 {
        time.seconds = time.seconds.saturating_sub(1);
        time.frac += 1.0;
    }
    time
}

impl Iterator for FileDecoder {
    type Item = i16;

    #[inline]
    fn next(&mut self) -> Option<i16> {
        if self.current_frame_offset >= self.buffer.samples().len() {
            let packet = self.format.next_packet().ok()?;
            let mut decoded = self.decoder.decode(&packet);
            for _ in 0..MAX_DECODE_RETRIES {
                if decoded.is_err() {
                    let packet = self.format.next_packet().ok()?;
                    decoded = self.decoder.decode(&packet);
                }
            }
            let decoded = decoded.ok()?;
            decoded.spec().clone_into(&mut self.spec);
            self.buffer = Self::buffer_for(decoded, &self.spec);
            self.current_frame_offset = 0;
        }

        let sample = *self.buffer.samples().get(self.current_frame_offset)?;
        self.current_frame_offset += 1;
        Some(sample)
    }
}

impl Source for FileDecoder {
    #[inline]
    fn current_frame_len(&self) -> Option<usize> {
        Some(self.buffer.samples().len())
    }

    #[inline]
    fn channels(&self) -> u16 {
        self.spec.channels.count() as u16
    }

    #[inline]
    fn sample_rate(&self) -> u32 {
        self.spec.rate
    }

    #[inline]
    fn total_duration(&self) -> Option<Duration> {
        self.total_duration.map(time_to_duration)
    }

    fn try_seek(&mut self, pos: Duration) -> std::result::Result<(), SeekError> {
        use symphonia::core::formats::{SeekMode, SeekTo};

        let seek_beyond_end = self
            .total_duration()
            .is_some_and(|dur| dur.saturating_sub(pos).as_millis() < 1);
        let time = if seek_beyond_end {
            skip_back_a_tiny_bit(self.total_duration.expect("total_duration() was Some"))
        } else {
            pos.as_secs_f64().into()
        };

        // Make sure the next sample is for the first channel.
        let to_skip = self.current_frame_offset % self.channels() as usize;
        let seek_res = self
            .format
            .seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time,
                    track_id: None,
                },
            )
            .map_err(|err| SeekError::Other(Box::new(err)))?;
        self.refine_position(seek_res)
            .map_err(|err| SeekError::Other(Box::new(err)))?;
        self.current_frame_offset += to_skip;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Equalizer
// ---------------------------------------------------------------------------

/// Shared, lock-free state so dragging a slider changes the sound immediately.
pub struct EqState {
    enabled: AtomicBool,
    gains: [AtomicU32; 5],
}

impl EqState {
    fn new(config: EqConfig) -> Self {
        let mut gains = [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)];
        for (slot, gain) in gains.iter_mut().zip(config.gains.iter()) {
            slot.store(gain.to_bits(), Ordering::Relaxed);
        }
        Self {
            enabled: AtomicBool::new(config.enabled),
            gains,
        }
    }

    fn set(&self, config: EqConfig) {
        self.enabled.store(config.enabled, Ordering::Relaxed);
        for (slot, gain) in self.gains.iter().zip(config.gains.iter()) {
            slot.store(gain.to_bits(), Ordering::Relaxed);
        }
    }

    fn get(&self) -> EqConfig {
        let mut gains = [0.0f32; 5];
        for (gain, slot) in gains.iter_mut().zip(self.gains.iter()) {
            *gain = f32::from_bits(slot.load(Ordering::Relaxed));
        }
        EqConfig {
            enabled: self.enabled.load(Ordering::Relaxed),
            gains,
        }
    }
}

/// One biquad peaking band (RBJ cookbook), transposed direct form II.
#[derive(Clone, Copy, Default)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    fn identity() -> Self {
        Self {
            b0: 1.0,
            ..Self::default()
        }
    }

    fn peaking(sample_rate: f32, frequency: f32, q: f32, gain_db: f32) -> Self {
        if gain_db.abs() < 0.01 {
            return Self::identity();
        }
        let a = 10f32.powf(gain_db / 40.0);
        let frequency = frequency.min(sample_rate * 0.45).max(10.0);
        let w0 = std::f32::consts::TAU * frequency / sample_rate;
        let alpha = w0.sin() / (2.0 * q);
        let cos = w0.cos();

        let a0 = 1.0 + alpha / a;
        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: (-2.0 * cos) / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: (-2.0 * cos) / a0,
            a2: (1.0 - alpha / a) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

/// Wraps a decoder and applies five peaking filters. Gains are read from the
/// shared state every 128 frames, so UI changes are heard within milliseconds.
struct EqSource<D> {
    inner: D,
    state: Arc<EqState>,
    filters: Vec<Biquad>,
    channels: usize,
    channel: usize,
    rate: f32,
    applied: EqConfig,
    countdown: u32,
}

impl<D> EqSource<D>
where
    D: Source,
    D::Item: rodio::Sample,
    f32: FromSample<D::Item>,
{
    fn new(inner: D, state: Arc<EqState>) -> Self {
        let channels = inner.channels().max(1) as usize;
        let rate = inner.sample_rate().max(8_000) as f32;
        let applied = state.get();
        let mut source = Self {
            inner,
            state,
            filters: vec![Biquad::default(); channels * EQ_FREQUENCIES.len()],
            channels,
            channel: 0,
            rate,
            applied,
            countdown: 0,
        };
        source.rebuild();
        source
    }

    fn rebuild(&mut self) {
        for channel in 0..self.channels {
            for (band, frequency) in EQ_FREQUENCIES.iter().enumerate() {
                let gain = self.applied.gains[band];
                self.filters[channel * EQ_FREQUENCIES.len() + band] =
                    Biquad::peaking(self.rate, *frequency, 0.9, gain);
            }
        }
    }

    fn sync(&mut self) {
        let config = self.state.get();
        if config != self.applied {
            self.applied = config;
            self.rebuild();
        }
    }

    fn reset(&mut self) {
        for filter in &mut self.filters {
            filter.reset();
        }
        self.channel = 0;
    }
}

impl<D> Iterator for EqSource<D>
where
    D: Source,
    D::Item: rodio::Sample,
    f32: FromSample<D::Item>,
{
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        let sample = f32::from_sample(self.inner.next()?);
        if self.countdown == 0 {
            self.sync();
            self.countdown = 128;
        }
        self.countdown -= 1;

        if !self.applied.enabled {
            // Still rotate the channel cursor so enabling mid-stream is in phase.
            self.channel = (self.channel + 1) % self.channels;
            return Some(sample);
        }

        let base = self.channel * EQ_FREQUENCIES.len();
        let mut value = sample;
        for band in 0..EQ_FREQUENCIES.len() {
            value = self.filters[base + band].process(value);
        }
        self.channel = (self.channel + 1) % self.channels;
        Some(value.clamp(-1.0, 1.0))
    }
}

impl<D> Source for EqSource<D>
where
    D: Source,
    D::Item: rodio::Sample,
    f32: FromSample<D::Item>,
{
    fn current_frame_len(&self) -> Option<usize> {
        self.inner.current_frame_len()
    }

    fn channels(&self) -> u16 {
        self.inner.channels()
    }

    fn sample_rate(&self) -> u32 {
        self.inner.sample_rate()
    }

    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        let result = self.inner.try_seek(pos);
        if result.is_ok() {
            self.reset();
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advances_through_queue_and_wraps_only_when_repeating() {
        assert_eq!(next_index(0, 3, RepeatMode::Off), Some(1));
        assert_eq!(next_index(2, 3, RepeatMode::Off), None);
        assert_eq!(next_index(2, 3, RepeatMode::All), Some(0));
        assert_eq!(next_index(2, 3, RepeatMode::One), Some(0));
        assert_eq!(next_index(0, 0, RepeatMode::All), None);
    }

    #[test]
    fn repeat_mode_cycles_off_all_one() {
        assert_eq!(RepeatMode::Off.cycle(), RepeatMode::All);
        assert_eq!(RepeatMode::All.cycle(), RepeatMode::One);
        assert_eq!(RepeatMode::One.cycle(), RepeatMode::Off);
    }

    fn sine(frequency: f32, rate: u32, samples: usize) -> Vec<f32> {
        (0..samples)
            .map(|index| {
                (index as f32 / rate as f32 * frequency * std::f32::consts::TAU).sin() * 0.4
            })
            .collect()
    }

    fn run_eq(samples: Vec<f32>, config: EqConfig) -> Vec<f32> {
        let source = rodio::buffer::SamplesBuffer::new(1, 44_100, samples);
        let state = Arc::new(EqState::new(config));
        EqSource::new(source, state).collect()
    }

    fn rms(samples: &[f32]) -> f32 {
        let slice = &samples[2_048..];
        (slice.iter().map(|s| s * s).sum::<f32>() / slice.len() as f32).sqrt()
    }

    #[test]
    fn flat_equalizer_is_transparent() {
        let input = sine(440.0, 44_100, 4_096);
        let output = run_eq(
            input.clone(),
            EqConfig {
                enabled: true,
                gains: [0.0; 5],
            },
        );
        for (a, b) in input.iter().zip(output.iter()) {
            assert!((a - b).abs() < 1e-6, "{a} != {b}");
        }
    }

    #[test]
    fn bass_boost_lifts_low_frequencies_only() {
        let low = EqConfig {
            enabled: true,
            gains: [9.0, 0.0, 0.0, 0.0, 0.0],
        };
        let boosted_low = run_eq(sine(60.0, 44_100, 12_288), low);
        let flat_low = run_eq(
            sine(60.0, 44_100, 12_288),
            EqConfig {
                enabled: true,
                gains: [0.0; 5],
            },
        );
        assert!(
            rms(&boosted_low) > rms(&flat_low) * 2.0,
            "60 Hz should be much louder with a 9 dB boost"
        );

        let boosted_high = run_eq(sine(12_000.0, 44_100, 12_288), low);
        let flat_high = run_eq(
            sine(12_000.0, 44_100, 12_288),
            EqConfig {
                enabled: true,
                gains: [0.0; 5],
            },
        );
        assert!(
            (rms(&boosted_high) - rms(&flat_high)).abs() < 0.02,
            "12 kHz should be barely affected by a 60 Hz band"
        );
    }

    #[test]
    fn disabled_equalizer_passes_samples_through() {
        let input = sine(1_000.0, 44_100, 2_048);
        let output = run_eq(
            input.clone(),
            EqConfig {
                enabled: false,
                gains: [12.0; 5],
            },
        );
        assert_eq!(input, output);
    }

    #[test]
    fn file_decoder_seeks_flac_in_both_directions() {
        // Regression: rodio's file wrapper reports no byte length, which made
        // Symphonia refuse to seek FLAC files. Generate a real FLAC with the
        // managed ffmpeg when available (skip on machines without it).
        let Some(ffmpeg) = crate::downloader::find_ffmpeg() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seek-tone.flac");
        let status = std::process::Command::new(ffmpeg)
            .args([
                "-y",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=3",
                "-ac",
                "2",
                "-c:a",
                "flac",
            ])
            .arg(&path)
            .status()
            .unwrap();
        if !status.success() {
            return;
        }

        let mut decoder = FileDecoder::open(&path).expect("open flac");
        let rate = decoder.sample_rate() as usize;
        let channels = decoder.channels() as usize;
        let total = decoder.total_duration().expect("duration");
        assert!(
            total > Duration::from_millis(2900) && total < Duration::from_millis(3100),
            "unexpected duration {total:?}"
        );

        // Reading a little first guarantees the seek happens mid-stream.
        let _: Vec<i16> = decoder.by_ref().take(4_096).collect();
        for (target_ms, remaining_s) in [(1500u64, 1.5f64), (500, 2.5)] {
            decoder
                .try_seek(Duration::from_millis(target_ms))
                .unwrap_or_else(|err| panic!("seek to {target_ms}ms failed: {err}"));
            let remaining = decoder.by_ref().take(rate * channels * 4).count();
            let expected = remaining_s * rate as f64 * channels as f64;
            let delta = (remaining as f64 - expected).abs();
            assert!(
                delta < rate as f64 * channels as f64 * 0.2,
                "after seeking to {target_ms}ms, remaining samples {remaining}, expected ~{expected}"
            );
        }
    }

    #[test]
    fn eq_state_round_trips_config() {
        let state = EqState::new(EqConfig::default());
        let config = EqConfig {
            enabled: true,
            gains: [-3.0, 0.5, 2.0, 4.5, 6.0],
        };
        state.set(config);
        assert_eq!(state.get(), config);
    }

    fn write_tone(path: &std::path::Path, seconds: f64) {
        let rate = 44_100u32;
        let samples = (rate as f64 * seconds) as u32;
        let data_len = samples * 2;
        let mut bytes = Vec::with_capacity(44 + data_len as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for sample in 0..samples {
            let phase = sample as f32 / rate as f32 * 440.0 * std::f32::consts::TAU;
            let value = (phase.sin() * 1200.0) as i16;
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        std::fs::write(path, bytes).unwrap();
    }

    fn queue_item(path: &std::path::Path, id: i64) -> QueueItem {
        QueueItem {
            id,
            title: format!("tone {id}"),
            artist: "test".into(),
            album: "test".into(),
            display: format!("tone {id}"),
            path: path.to_path_buf(),
            duration: Duration::from_millis(900),
        }
    }

    /// End-to-end check against the real audio thread. Skipped when the machine
    /// has no output device, so it stays green on headless builders.
    #[test]
    fn repeat_one_restarts_the_same_track() {
        let Ok(player) = Player::spawn() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.wav");
        let second = dir.path().join("second.wav");
        write_tone(&first, 0.9);
        write_tone(&second, 0.9);

        player
            .send(Cmd::SetRepeat(RepeatMode::One))
            .expect("set repeat");
        player
            .load(vec![queue_item(&first, 1), queue_item(&second, 2)])
            .expect("load queue");

        std::thread::sleep(Duration::from_millis(1500));
        let status = player.status().expect("status");

        assert!(!status.finished, "repeat-one should keep playing");
        assert_eq!(status.index, 0, "repeat-one should stay on the first track");
        assert!(
            status.elapsed < Duration::from_millis(900),
            "track should have restarted, elapsed {:?}",
            status.elapsed
        );
    }
}
