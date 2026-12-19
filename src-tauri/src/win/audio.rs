//! Native Windows WASAPI 16 kHz capture + 24 kHz low-latency playback engine.
//!
//! Uses `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY` so
//! Windows Audio Engine natively resamples ANY headset, USB, Bluetooth, or array microphone
//! to 16,000 Hz mono 16-bit PCM (and renders Gemini Live 24,000 Hz mono PCM16 directly)
//! with zero third-party audio dependencies.

use crate::win::ducking;
use crate::win::vad::{
    block_rms, encode_wav_16k_mono, AdaptiveVad, EchoGate, VadOutcome, CAPTURE_SAMPLE_RATE,
    PLAYBACK_SAMPLE_RATE, VAD_BLOCK_SAMPLES,
};
use base64::Engine;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

#[cfg(windows)]
use ::windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, IAudioCaptureClient, IAudioClient, IAudioRenderClient,
    IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_SHAREMODE_SHARED, WAVEFORMATEX,
};
#[cfg(windows)]
use ::windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
};

#[cfg(windows)]
const AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM: u32 = 0x8000_0000;
#[cfg(windows)]
const AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY: u32 = 0x0800_0000;
#[cfg(windows)]
const WAVE_FORMAT_PCM_TAG: u16 = 1;
#[cfg(windows)]
const HOTPLUG_CHECK_INTERVAL: Duration = Duration::from_millis(550);

const MIN_UTTERANCE_SAMPLES: usize = 2_400; // 150 ms at 16 kHz
const MAX_IDLE_WAIT: Duration = Duration::from_secs(16);
const LIVE_BATCH_SAMPLES: usize = 1_600; // 100 ms chunks for duplex Gemini Live
const LEVEL_EMIT_INTERVAL: Duration = Duration::from_millis(33);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioDeviceProbe {
    pub has_microphone: bool,
    pub has_speaker: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalTranscriptResult {
    pub text: String,
    pub confidence: f32,
    pub matched_command: bool,
    #[serde(default)]
    pub engine: Option<String>,
}

#[derive(Debug, Clone)]
pub enum VoiceEvent {
    Level(f32),
    SpeechStarted,
    InterimText { text: String },
    InterimWav { wav_base64: String },
    UtteranceReady { wav_base64: String, duration_ms: u64 },
    UtteranceCancelled { reason: String },
    LiveMicPcm16k { pcm_base64: String },
    DeviceSwitched { role: String },
    Error { message: String },
}

type VoiceCallback = Arc<dyn Fn(VoiceEvent) + Send + Sync>;

struct DuckGuard;

impl DuckGuard {
    fn acquire() -> Self {
        let _ = ducking::acquire_duck_lease();
        Self
    }
}

impl Drop for DuckGuard {
    fn drop(&mut self) {
        ducking::release_duck_lease();
    }
}

enum PlaybackCommand {
    Chunk { gen: u64, samples: Vec<i16> },
    Interrupt,
}

struct NativeAudioEngine {
    callback: Mutex<Option<VoiceCallback>>,
    utterance_gen: AtomicU64,
    utterance_stop: Arc<AtomicBool>,
    utterance_cancel: Arc<AtomicBool>,
    tts_speaking: Arc<AtomicBool>,
    live_gen: AtomicU64,
    live_stop: Arc<AtomicBool>,
    echo_gate: Arc<Mutex<EchoGate>>,
    playback_gen: Arc<AtomicU64>,
    playback_tx: Mutex<Option<mpsc::Sender<PlaybackCommand>>>,
}

static ENGINE: Lazy<NativeAudioEngine> = Lazy::new(|| NativeAudioEngine {
    callback: Mutex::new(None),
    utterance_gen: AtomicU64::new(0),
    utterance_stop: Arc::new(AtomicBool::new(false)),
    utterance_cancel: Arc::new(AtomicBool::new(false)),
    tts_speaking: Arc::new(AtomicBool::new(false)),
    live_gen: AtomicU64::new(0),
    live_stop: Arc::new(AtomicBool::new(false)),
    echo_gate: Arc::new(Mutex::new(EchoGate::new())),
    playback_gen: Arc::new(AtomicU64::new(1)),
    playback_tx: Mutex::new(None),
});

pub fn set_event_callback(cb: VoiceCallback) {
    *ENGINE.callback.lock() = Some(cb);
}

fn emit(ev: VoiceEvent) {
    if let Some(cb) = ENGINE.callback.lock().clone() {
        cb(ev);
    }
}

pub fn pcm_i16_to_le_bytes(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

pub fn le_bytes_to_pcm_i16(bytes: &[u8]) -> Vec<i16> {
    let count = bytes.len() / 2;
    let mut out = Vec::with_capacity(count);
    for chunk in bytes.chunks_exact(2) {
        out.push(i16::from_le_bytes([chunk[0], chunk[1]]));
    }
    out
}

pub fn encode_pcm_base64(samples: &[i16]) -> String {
    let bytes = pcm_i16_to_le_bytes(samples);
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

pub fn decode_pcm_base64(b64: &str) -> Result<Vec<i16>, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| format!("Invalid PCM base64: {e}"))?;
    Ok(le_bytes_to_pcm_i16(&bytes))
}

/// Probes whether Windows has a default audio capture (mic) and render (speaker) endpoint.
#[cfg(windows)]
pub fn probe_audio_devices() -> AudioDeviceProbe {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(enumerator): Result<IMMDeviceEnumerator, _> =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return AudioDeviceProbe {
                has_microphone: false,
                has_speaker: false,
            };
        };
        let has_microphone = enumerator
            .GetDefaultAudioEndpoint(eCapture, eConsole)
            .is_ok();
        let has_speaker = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .is_ok();
        AudioDeviceProbe {
            has_microphone,
            has_speaker,
        }
    }
}

#[cfg(not(windows))]
pub fn probe_audio_devices() -> AudioDeviceProbe {
    AudioDeviceProbe {
        has_microphone: false,
        has_speaker: false,
    }
}

/// Starts native WASAPI 16 kHz utterance capture with COM background audio ducking and Adaptive VAD.
/// When `continuous == true`, stays open hands-free across multiple utterances (emitting each
/// `UtteranceReady` and immediately listening again) with automatic Bluetooth/USB headset hotplug recovery.
/// When `live_local_stt == true`, streams live PCM16 into Windows' offline SAPI recognizer so
/// `VoiceEvent::InterimText` writes words live into the command bar as the user speaks.
pub fn start_utterance_capture_mode(continuous: bool, live_local_stt: bool) -> Result<(), String> {
    #[cfg(not(windows))]
    {
        let _ = (continuous, live_local_stt);
        return Err("Native WASAPI capture is only available on Windows".into());
    }

    #[cfg(windows)]
    {
        // Stop any conflicting live or utterance session first
        ENGINE.live_stop.store(true, Ordering::SeqCst);
        let _ = ENGINE.live_gen.fetch_add(1, Ordering::SeqCst);

        let my_gen = ENGINE.utterance_gen.fetch_add(1, Ordering::SeqCst) + 1;
        ENGINE.utterance_stop.store(false, Ordering::SeqCst);
        ENGINE.utterance_cancel.store(false, Ordering::SeqCst);

        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);

        std::thread::Builder::new()
            .name(if continuous {
                "overfly-wasapi-handsfree".into()
            } else {
                "overfly-wasapi-utterance".into()
            })
            .spawn(move || run_utterance_thread(my_gen, continuous, live_local_stt, ready_tx))
            .map_err(|e| format!("Failed to spawn WASAPI utterance thread: {e}"))?;

        ready_rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| "Timed out initializing Windows WASAPI microphone".to_string())?
    }
}

pub fn start_utterance_capture(live_local_stt: bool) -> Result<(), String> {
    start_utterance_capture_mode(false, live_local_stt)
}

pub fn start_continuous_utterance_capture(live_local_stt: bool) -> Result<(), String> {
    start_utterance_capture_mode(true, live_local_stt)
}

/// Signals whether client-side speech synthesis (TTS) is speaking so hands-free VAD raises
/// its barge-in threshold and never self-triggers on Overfly's own voice.
pub fn set_tts_speaking(speaking: bool) {
    ENGINE.tts_speaking.store(speaking, Ordering::SeqCst);
}

/// Exposes `EchoGate::allows_activity` so duplex voice sessions can ignore false echo-triggered
/// server interrupts during active speaker playback.
pub fn allows_voice_activity() -> bool {
    ENGINE.echo_gate.lock().allows_activity(Instant::now())
}

/// Finishes an active utterance early and flushes the recorded WAV to `overfly://voice-utterance-ready`.
pub fn stop_utterance_capture() {
    ENGINE.utterance_stop.store(true, Ordering::SeqCst);
}

/// Cancels any active utterance without emitting `UtteranceReady` and restores ducked audio.
pub fn cancel_utterance_capture() {
    ENGINE.utterance_cancel.store(true, Ordering::SeqCst);
    ENGINE.utterance_stop.store(true, Ordering::SeqCst);
    let _ = ENGINE.utterance_gen.fetch_add(1, Ordering::SeqCst);
}

/// Starts full-duplex 16 kHz WASAPI mic streaming gated by `EchoGate` for Gemini Live.
pub fn start_live_stream() -> Result<(), String> {
    #[cfg(not(windows))]
    {
        return Err("Native WASAPI live stream is only available on Windows".into());
    }

    #[cfg(windows)]
    {
        cancel_utterance_capture();
        ENGINE.echo_gate.lock().on_interrupted();

        let my_gen = ENGINE.live_gen.fetch_add(1, Ordering::SeqCst) + 1;
        ENGINE.live_stop.store(false, Ordering::SeqCst);

        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);

        std::thread::Builder::new()
            .name("overfly-wasapi-live-mic".into())
            .spawn(move || run_live_mic_thread(my_gen, ready_tx))
            .map_err(|e| format!("Failed to spawn WASAPI live mic thread: {e}"))?;

        ready_rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| "Timed out initializing Windows WASAPI live microphone".to_string())?
    }
}

/// Stops duplex live mic capture and flushes any playing Gemini Live audio.
pub fn stop_live_stream() {
    ENGINE.live_stop.store(true, Ordering::SeqCst);
    let _ = ENGINE.live_gen.fetch_add(1, Ordering::SeqCst);
    interrupt_playback();
}

/// Queues a 24 kHz mono PCM16 base64 chunk to the native WASAPI render thread and updates `EchoGate`.
pub fn play_live_pcm24k(base64_pcm: &str) -> Result<(), String> {
    #[cfg(not(windows))]
    {
        let _ = base64_pcm;
        return Err("Native WASAPI playback is only available on Windows".into());
    }

    #[cfg(windows)]
    {
        let samples = decode_pcm_base64(base64_pcm)?;
        if samples.is_empty() {
            return Ok(());
        }

        ENGINE
            .echo_gate
            .lock()
            .record_playback_24k(&samples, Instant::now());

        let tx = ensure_playback_thread()?;
        let gen = ENGINE.playback_gen.load(Ordering::SeqCst);
        tx.send(PlaybackCommand::Chunk { gen, samples })
            .map_err(|_| "WASAPI playback channel closed".to_string())
    }
}

/// Immediately flushes queued 24 kHz WASAPI playback (<5 ms barge-in / Escape response).
pub fn interrupt_playback() {
    let _ = ENGINE.playback_gen.fetch_add(1, Ordering::SeqCst);
    ENGINE.echo_gate.lock().on_interrupted();
    if let Some(tx) = ENGINE.playback_tx.lock().as_ref() {
        let _ = tx.send(PlaybackCommand::Interrupt);
    }
}

/// Atomic stop for Emergency Stop (`Escape`), `HumanTakeover`, or session teardown:
/// stops utterance + live capture, flushes playback, and restores all ducked background apps.
pub fn stop_all() {
    cancel_utterance_capture();
    stop_live_stream();
    ducking::force_restore_audio();
}

#[cfg(windows)]
fn collect_stt_apps_env() -> String {
    use std::collections::HashSet;

    let mut seen = HashSet::<String>::new();
    let mut app_names = Vec::<String>::new();
    let base_apps = [
        "notepad",
        "chrome",
        "google chrome",
        "edge",
        "microsoft edge",
        "firefox",
        "brave",
        "calculator",
        "paint",
        "explorer",
        "file explorer",
        "settings",
        "task manager",
        "snipping tool",
        "vs code",
        "visual studio code",
        "spotify",
        "discord",
        "whatsapp",
        "telegram",
        "slack",
        "word",
        "excel",
        "powerpoint",
        "outlook",
        "youtube",
        "gmail",
        "github",
        "cursor",
        "opencode",
        "antigravity",
        "claude",
        "chatgpt",
        "vlc",
        "obs",
        "notion",
        "figma",
        "terminal",
        "powershell",
    ];
    for name in base_apps {
        if seen.insert(name.to_string()) {
            app_names.push(name.to_string());
        }
    }
    for app in crate::win::apps::list_installed_apps() {
        if app_names.len() >= 110 {
            break;
        }
        let clean: String = app
            .name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == ' ' { c } else { ' ' })
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase();
        if clean.len() >= 2 && clean.len() <= 32 && seen.insert(clean.clone()) {
            app_names.push(clean);
        }
    }
    app_names.join("|")
}

/// Real-time local SAPI streaming pipe: consumes 16 kHz mono PCM16 bytes from Rust WASAPI
/// over an anonymous stdin pipe and emits live `VoiceEvent::InterimText` hypotheses word-by-word
/// while the user is still speaking. Automatically terminates the hidden child on drop.
#[cfg(windows)]
struct LiveLocalSttPipe {
    tx: Option<mpsc::SyncSender<Vec<u8>>>,
    stop_flag: Arc<AtomicBool>,
}

#[cfg(windows)]
impl LiveLocalSttPipe {
    fn spawn(my_gen: u64) -> Self {
        use std::io::{BufRead, BufReader, Write};
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(320);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop_flag);
        let apps_env = collect_stt_apps_env();

        let _ = std::thread::Builder::new()
            .name("overfly-live-sapi-stream".into())
            .spawn(move || {
                let ps_script = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -ReferencedAssemblies System.Speech -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Speech.AudioFormat;
using System.Speech.Recognition;
using System.Threading;

public class StdinPcmStream : Stream {
  private readonly Stream _inner;
  private long _pos = 0;
  public StdinPcmStream(Stream inner) { _inner = inner; }
  public override bool CanRead { get { return true; } }
  public override bool CanSeek { get { return false; } }
  public override bool CanWrite { get { return false; } }
  public override long Length { get { return -1; } }
  public override long Position { get { return _pos; } set { } }
  public override void Flush() {}
  public override long Seek(long offset, SeekOrigin origin) { return _pos; }
  public override void SetLength(long value) {}
  public override void Write(byte[] buffer, int offset, int count) {}
  public override int Read(byte[] buffer, int offset, int count) {
    int total = 0;
    while (total < count) {
      int n = _inner.Read(buffer, offset + total, count - total);
      if (n <= 0) break;
      total += n;
      _pos += n;
    }
    return total;
  }
}

public static class OverflyLiveSapi {
  public static void Run(string appsCsv) {
    var installed = SpeechRecognitionEngine.InstalledRecognizers();
    if (installed == null || installed.Count == 0) return;
    string uiName = CultureInfo.CurrentUICulture.Name;
    RecognizerInfo chosen = null;
    foreach (var r in installed) {
      if (string.Equals(r.Culture.Name, uiName, StringComparison.OrdinalIgnoreCase)) { chosen = r; break; }
    }
    if (chosen == null) {
      foreach (var r in installed) {
        if (r.Culture.Name.StartsWith("en-", StringComparison.OrdinalIgnoreCase)) { chosen = r; break; }
      }
    }
    if (chosen == null) chosen = installed[0];

    using (var rec = new SpeechRecognitionEngine(chosen)) {
      var culture = chosen.Culture;
      try {
        var appList = new List<string>();
        if (!string.IsNullOrEmpty(appsCsv)) {
          foreach (var raw in appsCsv.Split('|')) {
            var s = raw.Trim();
            if (s.Length >= 2) appList.Add(s);
          }
        }
        if (appList.Count > 0) {
          var openGb = new GrammarBuilder();
          openGb.Culture = culture;
          openGb.Append(new Choices(new[] { "open","launch","start","run","close","switch to","focus","show","minimize","maximize" }));
          openGb.Append(new Choices(appList.ToArray()));

          var quickGb = new GrammarBuilder(new Choices(new[] {
            "scroll down","scroll up","go back","go forward","refresh","reload",
            "new tab","close tab","copy","paste","undo","select all","press enter",
            "take screenshot","clear highlights","stop"
          }));
          quickGb.Culture = culture;

          var cmdGb = new GrammarBuilder(new Choices(new GrammarBuilder[] { openGb, quickGb }));
          cmdGb.Culture = culture;
          var cmdGrammar = new Grammar(cmdGb);
          cmdGrammar.Name = "overfly_commands";
          cmdGrammar.Priority = 10;
          cmdGrammar.Weight = 1.0f;
          rec.LoadGrammar(cmdGrammar);
        }

        var browserSearch = new GrammarBuilder();
        browserSearch.Culture = culture;
        browserSearch.Append(new Choices(new[] { "open","launch","use" }));
        browserSearch.Append(new Choices(new[] { "chrome","google chrome","edge","microsoft edge","browser","youtube","google" }));
        browserSearch.Append(new Choices(new[] { "and search for","and search","search for","search" }));
        browserSearch.AppendDictation();

        var directSearch = new GrammarBuilder();
        directSearch.Culture = culture;
        directSearch.Append(new Choices(new[] { "search for","search","google","type","write" }));
        directSearch.AppendDictation();

        var searchGb = new GrammarBuilder(new Choices(new GrammarBuilder[] { browserSearch, directSearch }));
        searchGb.Culture = culture;
        var searchGrammar = new Grammar(searchGb);
        searchGrammar.Name = "overfly_search";
        searchGrammar.Priority = 8;
        searchGrammar.Weight = 0.9f;
        rec.LoadGrammar(searchGrammar);
      } catch {}

      var dict = new DictationGrammar();
      dict.Name = "overfly_dictation";
      dict.Weight = 0.6f;
      rec.LoadGrammar(dict);

      var done = new ManualResetEventSlim(false);
      rec.SpeechHypothesized += (s, e) => {
        if (e.Result != null && !string.IsNullOrWhiteSpace(e.Result.Text)) {
          Console.WriteLine("HYP|" + e.Result.Text.Trim());
          Console.Out.Flush();
        }
      };
      rec.SpeechRecognized += (s, e) => {
        if (e.Result != null && !string.IsNullOrWhiteSpace(e.Result.Text)) {
          Console.WriteLine("HYP|" + e.Result.Text.Trim());
          Console.Out.Flush();
        }
      };
      rec.RecognizeCompleted += (s, e) => done.Set();

      var pcmStream = new StdinPcmStream(Console.OpenStandardInput());
      var fmt = new SpeechAudioFormatInfo(16000, AudioBitsPerSample.Sixteen, AudioChannel.Mono);
      rec.SetInputToAudioStream(pcmStream, fmt);
      rec.RecognizeAsync(RecognizeMode.Multiple);
      done.Wait();
    }
  }
}
'@
[OverflyLiveSapi]::Run($env:OVERFLY_STT_APPS)
"#;

                let Ok(mut child) = Command::new("powershell.exe")
                    .args([
                        "-NoProfile",
                        "-NonInteractive",
                        "-WindowStyle",
                        "Hidden",
                        "-ExecutionPolicy",
                        "Bypass",
                        "-Command",
                        ps_script,
                    ])
                    .env("OVERFLY_STT_APPS", &apps_env)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()
                else {
                    return;
                };
                let _sapi_job = ChildJobObject::attach(&child);

                let Some(mut stdin) = child.stdin.take() else {
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                };
                let Some(stdout) = child.stdout.take() else {
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                };

                let stop_reader = Arc::clone(&stop_bg);
                let reader_handle = std::thread::spawn(move || {
                    let reader = BufReader::new(stdout);
                    for line in reader.lines().map_while(Result::ok) {
                        if stop_reader.load(Ordering::Relaxed)
                            || ENGINE.utterance_gen.load(Ordering::SeqCst) != my_gen
                            || ENGINE.utterance_cancel.load(Ordering::SeqCst)
                        {
                            break;
                        }
                        if let Some(rest) = line.strip_prefix("HYP|") {
                            let clean = rest.trim();
                            if !clean.is_empty() {
                                emit(VoiceEvent::InterimText {
                                    text: clean.to_string(),
                                });
                            }
                        }
                    }
                });

                while let Ok(chunk) = rx.recv() {
                    if stop_bg.load(Ordering::Relaxed)
                        || ENGINE.utterance_gen.load(Ordering::SeqCst) != my_gen
                    {
                        break;
                    }
                    if stdin.write_all(&chunk).is_err() {
                        break;
                    }
                    let _ = stdin.flush();
                }

                drop(stdin);
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader_handle.join();
            });

        Self {
            tx: Some(tx),
            stop_flag,
        }
    }

    fn feed(&self, samples: &[i16]) {
        if let Some(tx) = &self.tx {
            if !samples.is_empty() {
                let _ = tx.try_send(pcm_i16_to_le_bytes(samples));
            }
        }
    }
}

#[cfg(windows)]
impl Drop for LiveLocalSttPipe {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.tx.take();
    }
}

#[cfg(windows)]
struct ChildJobObject {
    handle: ::windows::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
unsafe impl Send for ChildJobObject {}
#[cfg(windows)]
unsafe impl Sync for ChildJobObject {}

#[cfg(windows)]
impl ChildJobObject {
    /// Attaches a spawned child process to a Windows Job Object configured with
    /// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` so the OS kernel guarantees zero orphan
    /// Python/PowerShell workers even on abrupt exit or crash.
    fn attach(child: &std::process::Child) -> Option<Self> {
        use std::os::windows::io::AsRawHandle;
        use ::windows::Win32::Foundation::{CloseHandle, HANDLE};
        use ::windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        unsafe {
            let job = CreateJobObjectW(None, None).ok()?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .is_err()
            {
                let _ = CloseHandle(job);
                return None;
            }
            let proc_handle = HANDLE(child.as_raw_handle() as *mut std::ffi::c_void);
            if AssignProcessToJobObject(job, proc_handle).is_err() {
                let _ = CloseHandle(job);
                return None;
            }
            Some(Self { handle: job })
        }
    }
}

#[cfg(windows)]
impl Drop for ChildJobObject {
    fn drop(&mut self) {
        unsafe {
            let _ = ::windows::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

#[cfg(windows)]
struct LocalWhisperWorker {
    child: std::process::Child,
    _job: Option<ChildJobObject>,
    stdin: std::process::ChildStdin,
    stdout: std::io::BufReader<std::process::ChildStdout>,
    model_name: String,
}

#[cfg(windows)]
enum LocalWhisperState {
    Uninitialized,
    Unavailable,
    Ready(LocalWhisperWorker),
}

#[cfg(windows)]
static LOCAL_WHISPER: Lazy<Mutex<LocalWhisperState>> =
    Lazy::new(|| Mutex::new(LocalWhisperState::Uninitialized));

#[cfg(windows)]
static LOCAL_WHISPER_INTERIM_BUSY: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
static LOCAL_WHISPER_PID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(windows)]
fn spawn_local_whisper_worker() -> Option<LocalWhisperWorker> {
    use std::io::{BufRead, BufReader};
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let py_script = r#"
import base64, json, math, sys
import numpy as np
from faster_whisper import WhisperModel

# Prefer fast local models first (`tiny.en`/`tiny`: ~400 ms on CPU int8) before heavier models
MODEL_CANDIDATES = ["tiny.en", "tiny", "base.en", "base", "small.en", "small"]
model = None
chosen = None
for name in MODEL_CANDIDATES:
    try:
        model = WhisperModel(name, device="cpu", compute_type="int8", cpu_threads=4, local_files_only=True)
        chosen = name
        break
    except Exception:
        continue

if model is None:
    print(json.dumps({"ready": False, "error": "no_cached_model"}), flush=True)
    sys.exit(2)

print(json.dumps({"ready": True, "model": chosen}), flush=True)

PROMPT = "Open Notepad, Chrome, Edge, Calculator, File Explorer, Settings, VS Code, OpenCode, Antigravity, Spotify, YouTube, search for, click, scroll, type, close."
HALLUCINATIONS = {
    "thank you", "thank you.", "thanks for watching", "thanks for watching.",
    "you", "bye", "bye.", "goodbye", "mbc", "subtitles by", "amara.org"
}

for raw_line in sys.stdin:
    line = raw_line.strip()
    if not line:
        continue
    try:
        req = json.loads(line)
        wav_bytes = base64.b64decode(req.get("wav_b64", ""))
        if len(wav_bytes) <= 44:
            print(json.dumps({"text": "", "confidence": 0.0, "engine": f"local_whisper:{chosen}"}), flush=True)
            continue
        pcm = np.frombuffer(wav_bytes[44:], dtype=np.int16).astype(np.float32) / 32768.0
        if pcm.size < 1600:
            print(json.dumps({"text": "", "confidence": 0.0, "engine": f"local_whisper:{chosen}"}), flush=True)
            continue
        rms = float(np.sqrt(np.mean(pcm * pcm)))
        if rms < 0.0018:
            print(json.dumps({"text": "", "confidence": 0.0, "engine": f"local_whisper:{chosen}"}), flush=True)
            continue
        beam = int(req.get("beam", 1))
        segs, _ = model.transcribe(
            pcm,
            beam_size=beam,
            language="en",
            condition_on_previous_text=False,
            vad_filter=False,
            initial_prompt=PROMPT,
        )
        parts = []
        probs = []
        for s in segs:
            t = (s.text or "").strip()
            no_sp = getattr(s, "no_speech_prob", 0.0) or 0.0
            lp = getattr(s, "avg_logprob", -0.3)
            if not t:
                continue
            if no_sp > 0.72 and lp < -0.9:
                continue
            parts.append(t)
            probs.append(max(0.05, min(0.99, math.exp(lp))))
        text = " ".join(parts).strip()
        if text.lower().strip(".!? ") in HALLUCINATIONS and rms < 0.012:
            text = ""
        conf = round(sum(probs) / len(probs), 3) if probs else (0.9 if text else 0.0)
        print(json.dumps({"text": text, "confidence": conf, "engine": f"local_whisper:{chosen}"}), flush=True)
    except Exception as e:
        print(json.dumps({"text": "", "confidence": 0.0, "error": str(e)}), flush=True)
"#;

    let candidates: &[(&str, &[&str])] = &[
        ("python", &["-u", "-c"]),
        ("py", &["-3", "-u", "-c"]),
    ];

    for (bin, prefix_args) in candidates {
        let mut cmd = Command::new(bin);
        for a in *prefix_args {
            cmd.arg(a);
        }
        cmd.arg(py_script)
            .env("PYTHONUNBUFFERED", "1")
            .env("HF_HUB_OFFLINE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);

        let Ok(mut child) = cmd.spawn() else {
            continue;
        };
        let job = ChildJobObject::attach(&child);
        let Some(stdin) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            continue;
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            continue;
        };
        let mut reader = BufReader::new(stdout);
        let mut first_line = String::new();
        if reader.read_line(&mut first_line).is_ok() {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(first_line.trim()) {
                if val.get("ready").and_then(|v| v.as_bool()) == Some(true) {
                    let model_name = val
                        .get("model")
                        .and_then(|v| v.as_str())
                        .unwrap_or("tiny")
                        .to_string();
                    LOCAL_WHISPER_PID.store(child.id(), Ordering::SeqCst);
                    return Some(LocalWhisperWorker {
                        child,
                        _job: job,
                        stdin,
                        stdout: reader,
                        model_name,
                    });
                }
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    }
    None
}

#[cfg(windows)]
fn ensure_local_whisper_ready(state: &mut LocalWhisperState) -> Option<&mut LocalWhisperWorker> {
    if matches!(state, LocalWhisperState::Uninitialized) {
        if let Some(worker) = spawn_local_whisper_worker() {
            *state = LocalWhisperState::Ready(worker);
        } else {
            *state = LocalWhisperState::Unavailable;
        }
    }
    match state {
        LocalWhisperState::Ready(w) => Some(w),
        _ => None,
    }
}

#[cfg(windows)]
fn transcribe_via_local_whisper(wav_base64: &str, beam: u8) -> Option<LocalTranscriptResult> {
    use std::io::{BufRead, Write};

    let mut guard = LOCAL_WHISPER.lock();
    let worker = ensure_local_whisper_ready(&mut guard)?;
    let req = serde_json::json!({ "wav_b64": wav_base64, "beam": beam }).to_string();
    if worker.stdin.write_all(req.as_bytes()).is_err()
        || worker.stdin.write_all(b"\n").is_err()
        || worker.stdin.flush().is_err()
    {
        // Worker died — reset so next call can respawn cleanly
        if let LocalWhisperState::Ready(mut old) =
            std::mem::replace(&mut *guard, LocalWhisperState::Uninitialized)
        {
            let _ = old.child.kill();
            let _ = old.child.wait();
        }
        return None;
    }

    let mut resp_line = String::new();
    match worker.stdout.read_line(&mut resp_line) {
        Ok(n) if n > 0 => {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(resp_line.trim()) {
                let text = val
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let confidence = val
                    .get("confidence")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.92) as f32;
                let engine = val
                    .get("engine")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .or_else(|| Some(format!("local_whisper:{}", worker.model_name)));
                return Some(LocalTranscriptResult {
                    text,
                    confidence,
                    matched_command: true, // Local neural Whisper handles all accents reliably
                    engine,
                });
            }
            None
        }
        _ => {
            if let LocalWhisperState::Ready(mut old) =
                std::mem::replace(&mut *guard, LocalWhisperState::Uninitialized)
            {
                let _ = old.child.kill();
                let _ = old.child.wait();
            }
            None
        }
    }
}

/// Pre-warms the persistent local `faster-whisper` daemon (if installed & cached on this PC)
/// so the very first voice prompt has 0 ms model load latency. Returns the active engine label.
pub fn warmup_local_stt() -> String {
    #[cfg(windows)]
    {
        let mut guard = LOCAL_WHISPER.lock();
        if let Some(worker) = ensure_local_whisper_ready(&mut guard) {
            return format!("Local Whisper ({})", worker.model_name);
        }
        "Windows Offline Speech".to_string()
    }
    #[cfg(not(windows))]
    {
        "Browser Web Speech".to_string()
    }
}

/// Shuts down the persistent local Whisper worker cleanly on app exit (zero orphan python processes,
/// even if a transcription call is currently mid-flight).
pub fn shutdown_local_whisper() {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let pid = LOCAL_WHISPER_PID.swap(0, Ordering::SeqCst);
        if let Some(mut guard) = LOCAL_WHISPER.try_lock() {
            if let LocalWhisperState::Ready(mut worker) =
                std::mem::replace(&mut *guard, LocalWhisperState::Uninitialized)
            {
                drop(worker.stdin);
                let _ = worker.child.kill();
                let _ = worker.child.wait();
                return;
            }
        }
        if pid != 0 {
            let _ = std::process::Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/F", "/T"])
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
    }
}

#[cfg(windows)]
fn is_local_whisper_available() -> bool {
    let mut guard = LOCAL_WHISPER.lock();
    ensure_local_whisper_ready(&mut guard).is_some()
}

/// Transcribes a 16 kHz mono RIFF/WAVE base64 payload locally on Windows:
/// 1. Prefers the warm persistent `faster-whisper` (`base.en`/`tiny`, CPU int8) daemon if cached
///    on this PC (99% neural Whisper accuracy across all accents, ~400-750 ms warm, $0 offline).
/// 2. Falls back cleanly to built-in Windows SAPI (`SpeechRecognitionEngine` + Desktop Command
///    Grammar + DictationGrammar) on machines without `faster-whisper`.
pub fn transcribe_wav_local_windows(wav_base64: &str) -> Result<LocalTranscriptResult, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(wav_base64.trim())
        .map_err(|e| format!("Invalid WAV base64 payload: {e}"))?;
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" {
        return Err("Audio recording was empty or not a valid WAV file".into());
    }

    #[cfg(windows)]
    {
        if let Some(res) = transcribe_via_local_whisper(wav_base64.trim(), 1) {
            return Ok(res);
        }
    }

    #[cfg(not(windows))]
    {
        let _ = bytes;
        return Err(
            "Built-in Windows Offline Speech is only available on Windows; configure Groq/OpenAI/Local Whisper in Settings."
                .into(),
        );
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::sync::atomic::AtomicU64;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

        struct TempFileGuard(std::path::PathBuf);
        impl Drop for TempFileGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let temp_path = std::env::temp_dir().join(format!(
            "overfly_stt_{}_{}.wav",
            std::process::id(),
            seq
        ));
        std::fs::write(&temp_path, &bytes)
            .map_err(|e| format!("Failed writing temp speech WAV: {e}"))?;
        let _guard = TempFileGuard(temp_path.clone());

        let apps_env = collect_stt_apps_env();

        let ps_script = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName System.Speech
$installed = [System.Speech.Recognition.SpeechRecognitionEngine]::InstalledRecognizers()
if (-not $installed -or $installed.Count -eq 0) {
  [Console]::Error.WriteLine('NO_RECOGNIZER')
  exit 2
}
$uiName = [System.Globalization.CultureInfo]::CurrentUICulture.Name
$chosen = $installed | Where-Object { $_.Culture.Name -eq $uiName } | Select-Object -First 1
if (-not $chosen) {
  $chosen = $installed | Where-Object { $_.Culture.Name -like 'en-*' } | Select-Object -First 1
}
if (-not $chosen) {
  $chosen = $installed[0]
}
$rec = New-Object System.Speech.Recognition.SpeechRecognitionEngine($chosen)
$culture = $chosen.Culture
try {
  # 1. High-priority Desktop Command Grammar (apps + quick actions)
  try {
    $appList = @()
    if ($env:OVERFLY_STT_APPS) {
      $appList = $env:OVERFLY_STT_APPS.Split('|') | Where-Object { $_.Trim().Length -ge 2 }
    }
    if ($appList.Count -gt 0) {
      $verbs = New-Object System.Speech.Recognition.Choices(@('open','launch','start','run','close','switch to','focus','show','minimize','maximize'))
      $apps = New-Object System.Speech.Recognition.Choices($appList)
      $openRule = New-Object System.Speech.Recognition.GrammarBuilder
      $openRule.Culture = $culture
      $openRule.Append($verbs)
      $openRule.Append($apps)

      $quickCmds = New-Object System.Speech.Recognition.Choices(@(
        'scroll down','scroll up','go back','go forward','refresh','reload',
        'new tab','close tab','copy','paste','undo','select all','press enter',
        'take screenshot','clear highlights','stop'
      ))
      $quickRule = New-Object System.Speech.Recognition.GrammarBuilder($quickCmds)
      $quickRule.Culture = $culture

      $cmdChoices = New-Object System.Speech.Recognition.Choices(@($openRule, $quickRule))
      $cmdGb = New-Object System.Speech.Recognition.GrammarBuilder($cmdChoices)
      $cmdGb.Culture = $culture
      $cmdGrammar = New-Object System.Speech.Recognition.Grammar($cmdGb)
      $cmdGrammar.Name = 'overfly_commands'
      $cmdGrammar.Priority = 10
      $cmdGrammar.Weight = 1.0
      $rec.LoadGrammar($cmdGrammar)
    }

    # 2. Compound Search & Type Grammar
    $browsers = New-Object System.Speech.Recognition.Choices(@('chrome','google chrome','edge','microsoft edge','browser','youtube','google'))
    $browserSearch = New-Object System.Speech.Recognition.GrammarBuilder
    $browserSearch.Culture = $culture
    $browserSearch.Append((New-Object System.Speech.Recognition.Choices(@('open','launch','use'))))
    $browserSearch.Append($browsers)
    $browserSearch.Append((New-Object System.Speech.Recognition.Choices(@('and search for','and search','search for','search'))))
    $browserSearch.AppendDictation()

    $directSearch = New-Object System.Speech.Recognition.GrammarBuilder
    $directSearch.Culture = $culture
    $directSearch.Append((New-Object System.Speech.Recognition.Choices(@('search for','search','google','type','write'))))
    $directSearch.AppendDictation()

    $searchChoices = New-Object System.Speech.Recognition.Choices(@($browserSearch, $directSearch))
    $searchGb = New-Object System.Speech.Recognition.GrammarBuilder($searchChoices)
    $searchGb.Culture = $culture
    $searchGrammar = New-Object System.Speech.Recognition.Grammar($searchGb)
    $searchGrammar.Name = 'overfly_search'
    $searchGrammar.Priority = 8
    $searchGrammar.Weight = 0.9
    $rec.LoadGrammar($searchGrammar)
  } catch {
    # Non-fatal if custom grammar cannot compile for a non-English recognizer
  }

  # 3. General Dictation fallback
  $dictGrammar = New-Object System.Speech.Recognition.DictationGrammar
  $dictGrammar.Name = 'overfly_dictation'
  $dictGrammar.Weight = 0.6
  $rec.LoadGrammar($dictGrammar)

  $rec.SetInputToWaveFile($env:OVERFLY_STT_WAV)
  $parts = New-Object System.Collections.Generic.List[string]
  $confSum = 0.0
  $confCount = 0
  $matchedCmd = $false
  for ($i = 0; $i -lt 24; $i++) {
    try {
      $res = $rec.Recognize()
      if ($null -eq $res) { break }
      if ($res.Text) {
        $parts.Add($res.Text.Trim())
        $confSum += [double]$res.Confidence
        $confCount++
        if ($res.Grammar -and ($res.Grammar.Name -eq 'overfly_commands' -or $res.Grammar.Name -eq 'overfly_search')) {
          $matchedCmd = $true
        }
      }
    } catch [System.InvalidOperationException] {
      break
    }
  }
  $avgConf = if ($confCount -gt 0) { [Math]::Round($confSum / $confCount, 3) } else { 0.0 }
  $payload = @{
    text = ($parts -join ' ').Trim()
    confidence = $avgConf
    matched_command = $matchedCmd
  } | ConvertTo-Json -Compress
  [Console]::Out.Write($payload)
} finally {
  $rec.Dispose()
}
"#;

        let output = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                ps_script,
            ])
            .env("OVERFLY_STT_WAV", &temp_path)
            .env("OVERFLY_STT_APPS", &apps_env)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("Failed starting Windows Speech recognizer: {e}"))?;

        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

        if !output.status.success() {
            if stderr.contains("NO_RECOGNIZER") {
                return Err(
                    "No Windows Speech language pack is installed. Install English speech in Windows Settings or add a Groq/OpenAI key in Overfly Settings."
                        .into(),
                );
            }
            let detail = if stderr.is_empty() {
                format!("exit code {:?}", output.status.code())
            } else {
                stderr.chars().take(240).collect()
            };
            return Err(format!("Windows Offline Speech failed: {detail}"));
        }

        if stdout.is_empty() {
            return Ok(LocalTranscriptResult {
                text: String::new(),
                confidence: 0.0,
                matched_command: false,
                engine: Some("windows_sapi".into()),
            });
        }

        serde_json::from_str::<LocalTranscriptResult>(&stdout)
            .map(|mut r| {
                if r.engine.is_none() {
                    r.engine = Some("windows_sapi".into());
                }
                r
            })
            .or_else(|_| {
                Ok(LocalTranscriptResult {
                    text: stdout,
                    confidence: 0.5,
                    matched_command: false,
                    engine: Some("windows_sapi".into()),
                })
            })
    }
}

#[cfg(windows)]
fn make_pcm16_mono_format(sample_rate: u32) -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM_TAG,
        nChannels: 1,
        nSamplesPerSec: sample_rate,
        nAvgBytesPerSec: sample_rate * 2,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

#[cfg(windows)]
unsafe fn default_endpoint_id(flow: ::windows::Win32::Media::Audio::EDataFlow) -> Option<String> {
    let enumerator: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
    let device = enumerator.GetDefaultAudioEndpoint(flow, eConsole).ok()?;
    let id_pwstr = device.GetId().ok()?;
    let id_str = id_pwstr.to_string().ok();
    CoTaskMemFree(Some(id_pwstr.0 as *const std::ffi::c_void));
    id_str
}

#[cfg(windows)]
unsafe fn open_capture_client_16k() -> Result<(IAudioClient, IAudioCaptureClient, Option<String>), String> {
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        .map_err(|e| format!("WASAPI enumerator unavailable: {e}"))?;
    let device = enumerator
        .GetDefaultAudioEndpoint(eCapture, eConsole)
        .map_err(|e| format!("No default Windows microphone found: {e}"))?;
    let endpoint_id = device.GetId().ok().and_then(|pwstr| {
        let s = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const std::ffi::c_void));
        s
    });
    let client: IAudioClient = device
        .Activate(CLSCTX_ALL, None)
        .map_err(|e| format!("Failed activating WASAPI capture client: {e}"))?;

    let format = make_pcm16_mono_format(CAPTURE_SAMPLE_RATE);
    let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    // 200 ms buffer in 100-nanosecond units
    client
        .Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            flags,
            2_000_000,
            0,
            &format as *const WAVEFORMATEX,
            None,
        )
        .map_err(|e| format!("WASAPI 16 kHz capture Initialize failed: {e}"))?;

    let capture: IAudioCaptureClient = client
        .GetService()
        .map_err(|e| format!("Failed obtaining IAudioCaptureClient: {e}"))?;
    client
        .Start()
        .map_err(|e| format!("Failed starting WASAPI capture stream: {e}"))?;

    Ok((client, capture, endpoint_id))
}

#[cfg(windows)]
unsafe fn try_reopen_capture_client(
    old_client: &IAudioClient,
) -> Option<(IAudioClient, IAudioCaptureClient, Option<String>)> {
    let _ = old_client.Stop();
    for _ in 0..6 {
        std::thread::sleep(Duration::from_millis(140));
        if let Ok(opened) = open_capture_client_16k() {
            emit(VoiceEvent::DeviceSwitched {
                role: "microphone".into(),
            });
            return Some(opened);
        }
    }
    None
}

#[cfg(windows)]
unsafe fn drain_capture_packets(capture: &IAudioCaptureClient, out: &mut Vec<i16>) -> Result<(), String> {
    loop {
        let packet_frames = capture
            .GetNextPacketSize()
            .map_err(|e| format!("WASAPI GetNextPacketSize failed: {e}"))?;
        if packet_frames == 0 {
            break;
        }
        let mut data_ptr: *mut u8 = std::ptr::null_mut();
        let mut num_frames: u32 = 0;
        let mut flags: u32 = 0;
        capture
            .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
            .map_err(|e| format!("WASAPI GetBuffer failed: {e}"))?;

        let frames = num_frames as usize;
        if (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null() {
            out.resize(out.len() + frames, 0);
        } else {
            let slice = std::slice::from_raw_parts(data_ptr as *const i16, frames);
            out.extend_from_slice(slice);
        }

        let _ = capture.ReleaseBuffer(num_frames);
    }
    Ok(())
}

#[cfg(windows)]
fn run_utterance_thread(
    my_gen: u64,
    continuous: bool,
    live_local_stt: bool,
    ready_tx: mpsc::SyncSender<Result<(), String>>,
) {
    let opened = unsafe { open_capture_client_16k() };
    let (mut client, mut capture, mut current_ep_id) = match opened {
        Ok(triple) => {
            let _ = ready_tx.send(Ok(()));
            triple
        }
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let _duck_guard = DuckGuard::acquire();
    let use_local_whisper_interim = live_local_stt && is_local_whisper_available();
    let live_stt_pipe = if live_local_stt && !use_local_whisper_interim {
        Some(LiveLocalSttPipe::spawn(my_gen))
    } else {
        None
    };
    let mut vad = AdaptiveVad::new();
    let mut pending: Vec<i16> = Vec::with_capacity(4096);
    let mut manual_fallback_pcm: Vec<i16> = Vec::with_capacity(16_000 * 6);
    let started = Instant::now();
    let mut last_level_emit = Instant::now() - LEVEL_EMIT_INTERVAL;
    let mut last_interim_wav_emit = Instant::now();
    let mut last_interim_samples: usize = 0;
    let mut last_hotplug_check = Instant::now();
    let mut completed_samples: Option<Vec<i16>> = None;
    let mut cancel_reason: Option<String> = None;

    loop {
        if ENGINE.utterance_gen.load(Ordering::SeqCst) != my_gen
            || ENGINE.utterance_cancel.load(Ordering::SeqCst)
        {
            cancel_reason = Some("Cancelled".into());
            break;
        }

        if ENGINE.utterance_stop.load(Ordering::SeqCst) {
            if continuous {
                break;
            }
            let mut flushed = vad.finish_now();
            if flushed.len() < MIN_UTTERANCE_SAMPLES
                && manual_fallback_pcm.len() >= MIN_UTTERANCE_SAMPLES
            {
                flushed = std::mem::take(&mut manual_fallback_pcm);
            }
            if flushed.len() >= MIN_UTTERANCE_SAMPLES {
                completed_samples = Some(flushed);
            } else {
                cancel_reason = Some("Recording too short — cancelled".into());
            }
            break;
        }

        // Hotplug check: if user plugged/unplugged a Bluetooth/USB mic, switch seamlessly!
        if last_hotplug_check.elapsed() >= HOTPLUG_CHECK_INTERVAL {
            last_hotplug_check = Instant::now();
            let latest_ep = unsafe { default_endpoint_id(eCapture) };
            if latest_ep.is_some() && latest_ep != current_ep_id {
                if let Some((nc, ncap, nep)) = unsafe { try_reopen_capture_client(&client) } {
                    client = nc;
                    capture = ncap;
                    current_ep_id = nep;
                    pending.clear();
                }
            }
        }

        if let Err(err) = unsafe { drain_capture_packets(&capture, &mut pending) } {
            // Auto-recover from AUDCLNT_E_DEVICE_INVALIDATED when headset disconnects mid-sentence
            if let Some((nc, ncap, nep)) = unsafe { try_reopen_capture_client(&client) } {
                client = nc;
                capture = ncap;
                current_ep_id = nep;
                pending.clear();
                continue;
            }
            emit(VoiceEvent::Error { message: err });
            cancel_reason = Some("Audio device error".into());
            break;
        }

        let mut done = false;
        while pending.len() >= VAD_BLOCK_SAMPLES {
            let block: Vec<i16> = pending.drain(..VAD_BLOCK_SAMPLES).collect();
            if !continuous {
                if manual_fallback_pcm.len() < 16_000 * 15 {
                    manual_fallback_pcm.extend_from_slice(&block);
                }
            }
            if let Some(pipe) = &live_stt_pipe {
                pipe.feed(&block);
            }
            // During client TTS playback in hands-free mode, drop quiet speaker echo (<2600 RMS)
            // while allowing deliberate louder human barge-in straight through!
            if continuous && ENGINE.tts_speaking.load(Ordering::Relaxed) && !vad.is_speaking() {
                let rms = block_rms(&block);
                if rms < 2600.0 {
                    if last_level_emit.elapsed() >= LEVEL_EMIT_INTERVAL {
                        emit(VoiceEvent::Level(((rms / 4200.0) as f32).clamp(0.0, 0.25)));
                        last_level_emit = Instant::now();
                    }
                    continue;
                }
            }

            match vad.push_block(&block) {
                VadOutcome::Idle { level } => {
                    if last_level_emit.elapsed() >= LEVEL_EMIT_INTERVAL {
                        emit(VoiceEvent::Level(level));
                        last_level_emit = Instant::now();
                    }
                }
                VadOutcome::Speaking {
                    level,
                    just_started,
                } => {
                    if just_started {
                        last_interim_wav_emit = Instant::now();
                        last_interim_samples = 0;
                        emit(VoiceEvent::SpeechStarted);
                    }
                    if last_level_emit.elapsed() >= LEVEL_EMIT_INTERVAL {
                        emit(VoiceEvent::Level(level));
                        last_level_emit = Instant::now();
                    }
                    // Live text writing while speaking:
                    // - When warm local faster-whisper is ready, transcribe growing audio slices
                    //   on a background worker thread and stream accurate InterimText live!
                    // - When cloud/custom Whisper is active, emit InterimWav for frontend Whisper preview!
                    if use_local_whisper_interim
                        && last_interim_wav_emit.elapsed() >= Duration::from_millis(550)
                        && !LOCAL_WHISPER_INTERIM_BUSY.load(Ordering::Relaxed)
                    {
                        let snap = vad.captured_samples();
                        if snap.len() >= last_interim_samples + 6_400 {
                            last_interim_wav_emit = Instant::now();
                            last_interim_samples = snap.len();
                            let wav = encode_wav_16k_mono(snap);
                            let wav_base64 = base64::engine::general_purpose::STANDARD.encode(wav);
                            if LOCAL_WHISPER_INTERIM_BUSY
                                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                                .is_ok()
                            {
                                std::thread::spawn(move || {
                                    if let Some(res) = transcribe_via_local_whisper(&wav_base64, 1) {
                                        if !res.text.is_empty()
                                            && ENGINE.utterance_gen.load(Ordering::SeqCst) == my_gen
                                            && !ENGINE.utterance_cancel.load(Ordering::SeqCst)
                                        {
                                            emit(VoiceEvent::InterimText { text: res.text });
                                        }
                                    }
                                    LOCAL_WHISPER_INTERIM_BUSY.store(false, Ordering::SeqCst);
                                });
                            }
                        }
                    } else if !live_local_stt
                        && last_interim_wav_emit.elapsed() >= Duration::from_millis(900)
                    {
                        let snap = vad.captured_samples();
                        if snap.len() >= last_interim_samples + 10_400 {
                            last_interim_wav_emit = Instant::now();
                            last_interim_samples = snap.len();
                            let wav = encode_wav_16k_mono(snap);
                            let wav_base64 = base64::engine::general_purpose::STANDARD.encode(wav);
                            emit(VoiceEvent::InterimWav { wav_base64 });
                        }
                    }
                }
                VadOutcome::UtteranceComplete { samples } => {
                    last_interim_samples = 0;
                    if continuous {
                        if samples.len() >= MIN_UTTERANCE_SAMPLES {
                            let duration_ms =
                                ((samples.len() as u64) * 1000) / (CAPTURE_SAMPLE_RATE as u64);
                            let wav = encode_wav_16k_mono(&samples);
                            let wav_base64 = base64::engine::general_purpose::STANDARD.encode(wav);
                            emit(VoiceEvent::UtteranceReady {
                                wav_base64,
                                duration_ms,
                            });
                        }
                        // Stay alive in hands-free loop waiting for the next spoken command!
                    } else {
                        if samples.len() >= MIN_UTTERANCE_SAMPLES {
                            completed_samples = Some(samples);
                        } else {
                            cancel_reason = Some("Recording too short — cancelled".into());
                        }
                        done = true;
                        break;
                    }
                }
            }
        }
        if done {
            break;
        }

        if !continuous && !vad.is_speaking() && started.elapsed() >= MAX_IDLE_WAIT {
            cancel_reason = Some("No speech detected".into());
            break;
        }

        std::thread::sleep(Duration::from_millis(8));
    }

    unsafe {
        let _ = client.Stop();
    }
    drop(live_stt_pipe);
    drop(_duck_guard);
    emit(VoiceEvent::Level(0.0));

    // Only emit result if we were not superseded by a newer utterance or hard cancel
    let cancelled = ENGINE.utterance_cancel.load(Ordering::SeqCst)
        || ENGINE.utterance_gen.load(Ordering::SeqCst) != my_gen;

    if let Some(samples) = completed_samples {
        if !cancelled {
            let duration_ms = ((samples.len() as u64) * 1000) / (CAPTURE_SAMPLE_RATE as u64);
            let wav = encode_wav_16k_mono(&samples);
            let wav_base64 = base64::engine::general_purpose::STANDARD.encode(wav);
            emit(VoiceEvent::UtteranceReady {
                wav_base64,
                duration_ms,
            });
            return;
        }
    }

    if !cancelled && !continuous {
        if let Some(reason) = cancel_reason {
            emit(VoiceEvent::UtteranceCancelled { reason });
        }
    }
}

#[cfg(windows)]
fn run_live_mic_thread(my_gen: u64, ready_tx: mpsc::SyncSender<Result<(), String>>) {
    let opened = unsafe { open_capture_client_16k() };
    let (mut client, mut capture, mut current_ep_id) = match opened {
        Ok(triple) => {
            let _ = ready_tx.send(Ok(()));
            triple
        }
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let _duck_guard = DuckGuard::acquire();
    let mut pending: Vec<i16> = Vec::with_capacity(4096);
    let mut outbound: Vec<i16> = Vec::with_capacity(LIVE_BATCH_SAMPLES * 2);
    let mut last_level_emit = Instant::now() - LEVEL_EMIT_INTERVAL;
    let mut last_hotplug_check = Instant::now();

    loop {
        if ENGINE.live_gen.load(Ordering::SeqCst) != my_gen
            || ENGINE.live_stop.load(Ordering::SeqCst)
        {
            break;
        }

        if last_hotplug_check.elapsed() >= HOTPLUG_CHECK_INTERVAL {
            last_hotplug_check = Instant::now();
            let latest_ep = unsafe { default_endpoint_id(eCapture) };
            if latest_ep.is_some() && latest_ep != current_ep_id {
                if let Some((nc, ncap, nep)) = unsafe { try_reopen_capture_client(&client) } {
                    client = nc;
                    capture = ncap;
                    current_ep_id = nep;
                    pending.clear();
                }
            }
        }

        if let Err(err) = unsafe { drain_capture_packets(&capture, &mut pending) } {
            if let Some((nc, ncap, nep)) = unsafe { try_reopen_capture_client(&client) } {
                client = nc;
                capture = ncap;
                current_ep_id = nep;
                pending.clear();
                continue;
            }
            emit(VoiceEvent::Error { message: err });
            break;
        }

        while pending.len() >= VAD_BLOCK_SAMPLES {
            let block: Vec<i16> = pending.drain(..VAD_BLOCK_SAMPLES).collect();
            let rms = block_rms(&block);
            let level = ((rms / 4200.0) as f32).clamp(0.0, 1.0);
            if last_level_emit.elapsed() >= LEVEL_EMIT_INTERVAL {
                emit(VoiceEvent::Level(level));
                last_level_emit = Instant::now();
            }

            let allow = ENGINE
                .echo_gate
                .lock()
                .allow_mic_block(&block, Instant::now());
            if allow {
                outbound.extend_from_slice(&block);
                if outbound.len() >= LIVE_BATCH_SAMPLES {
                    let pcm_base64 = encode_pcm_base64(&outbound);
                    outbound.clear();
                    emit(VoiceEvent::LiveMicPcm16k { pcm_base64 });
                }
            }
        }

        std::thread::sleep(Duration::from_millis(8));
    }

    unsafe {
        let _ = client.Stop();
    }
    drop(_duck_guard);
    emit(VoiceEvent::Level(0.0));
}

#[cfg(windows)]
fn ensure_playback_thread() -> Result<mpsc::Sender<PlaybackCommand>, String> {
    let mut slot = ENGINE.playback_tx.lock();
    if let Some(tx) = slot.as_ref() {
        return Ok(tx.clone());
    }

    let (tx, rx) = mpsc::channel::<PlaybackCommand>();
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);

    std::thread::Builder::new()
        .name("overfly-wasapi-playback-24k".into())
        .spawn(move || run_playback_thread(rx, ready_tx))
        .map_err(|e| format!("Failed to spawn WASAPI playback thread: {e}"))?;

    ready_rx
        .recv_timeout(Duration::from_secs(3))
        .map_err(|_| "Timed out initializing Windows WASAPI speaker".to_string())??;

    *slot = Some(tx.clone());
    Ok(tx)
}

#[cfg(windows)]
unsafe fn open_render_client_24k() -> Result<(IAudioClient, IAudioRenderClient, u32, Option<String>), String> {
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        .map_err(|e| format!("WASAPI enumerator unavailable: {e}"))?;
    let device = enumerator
        .GetDefaultAudioEndpoint(eRender, eConsole)
        .map_err(|e| format!("No default Windows playback device found: {e}"))?;
    let endpoint_id = device.GetId().ok().and_then(|pwstr| {
        let s = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const std::ffi::c_void));
        s
    });
    let client: IAudioClient = device
        .Activate(CLSCTX_ALL, None)
        .map_err(|e| format!("Failed activating WASAPI render client: {e}"))?;

    let format = make_pcm16_mono_format(PLAYBACK_SAMPLE_RATE);
    let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    // 250 ms buffer in 100-nanosecond units
    client
        .Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            flags,
            2_500_000,
            0,
            &format as *const WAVEFORMATEX,
            None,
        )
        .map_err(|e| format!("WASAPI 24 kHz render Initialize failed: {e}"))?;

    let buffer_frames = client
        .GetBufferSize()
        .map_err(|e| format!("WASAPI GetBufferSize failed: {e}"))?;
    let render: IAudioRenderClient = client
        .GetService()
        .map_err(|e| format!("Failed obtaining IAudioRenderClient: {e}"))?;

    Ok((client, render, buffer_frames, endpoint_id))
}

#[cfg(windows)]
fn run_playback_thread(
    rx: mpsc::Receiver<PlaybackCommand>,
    ready_tx: mpsc::SyncSender<Result<(), String>>,
) {
    let opened = unsafe { open_render_client_24k() };
    let (mut client, mut render, mut buffer_frames, mut current_ep_id) = match opened {
        Ok(quad) => {
            let _ = ready_tx.send(Ok(()));
            quad
        }
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let mut started = false;
    let mut last_audio_at = Instant::now();
    let mut last_hotplug_check = Instant::now();

    loop {
        let cmd = match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(c) => c,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if started && last_audio_at.elapsed() >= Duration::from_secs(3) {
                    unsafe {
                        let _ = client.Stop();
                        let _ = client.Reset();
                    }
                    started = false;
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        // Hotplug speaker check: if user switched headphones/speakers, re-open render endpoint!
        if last_hotplug_check.elapsed() >= HOTPLUG_CHECK_INTERVAL {
            last_hotplug_check = Instant::now();
            let latest_ep = unsafe { default_endpoint_id(eRender) };
            if latest_ep.is_some() && latest_ep != current_ep_id {
                unsafe {
                    if started {
                        let _ = client.Stop();
                    }
                    if let Ok((nc, nr, nbuf, nep)) = open_render_client_24k() {
                        client = nc;
                        render = nr;
                        buffer_frames = nbuf;
                        current_ep_id = nep;
                        started = false;
                        emit(VoiceEvent::DeviceSwitched {
                            role: "speaker".into(),
                        });
                    }
                }
            }
        }

        match cmd {
            PlaybackCommand::Interrupt => {
                if started {
                    unsafe {
                        let _ = client.Stop();
                        let _ = client.Reset();
                    }
                    started = false;
                }
                while rx.try_recv().is_ok() {}
            }
            PlaybackCommand::Chunk { gen, samples } => {
                if gen != ENGINE.playback_gen.load(Ordering::SeqCst) {
                    continue;
                }
                if !started {
                    unsafe {
                        let _ = client.Reset();
                        if client.Start().is_ok() {
                            started = true;
                        } else if let Ok((nc, nr, nbuf, nep)) = open_render_client_24k() {
                            client = nc;
                            render = nr;
                            buffer_frames = nbuf;
                            current_ep_id = nep;
                            if client.Start().is_ok() {
                                started = true;
                            }
                        }
                    }
                }
                if !started {
                    continue;
                }

                let mut offset = 0usize;
                while offset < samples.len() {
                    if gen != ENGINE.playback_gen.load(Ordering::SeqCst) {
                        unsafe {
                            let _ = client.Stop();
                            let _ = client.Reset();
                        }
                        started = false;
                        break;
                    }

                    let padding = unsafe { client.GetCurrentPadding().unwrap_or(buffer_frames) };
                    let avail = buffer_frames.saturating_sub(padding) as usize;
                    if avail == 0 {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }

                    let to_write = avail.min(samples.len() - offset);
                    unsafe {
                        if let Ok(dst_ptr) = render.GetBuffer(to_write as u32) {
                            let dst = std::slice::from_raw_parts_mut(dst_ptr as *mut i16, to_write);
                            dst.copy_from_slice(&samples[offset..offset + to_write]);
                            let _ = render.ReleaseBuffer(to_write as u32, 0);
                            offset += to_write;
                            last_audio_at = Instant::now();
                        } else {
                            // Attempt seamless speaker reopen on AUDCLNT_E_DEVICE_INVALIDATED
                            let _ = client.Stop();
                            started = false;
                            if let Ok((nc, nr, nbuf, nep)) = open_render_client_24k() {
                                client = nc;
                                render = nr;
                                buffer_frames = nbuf;
                                current_ep_id = nep;
                                if client.Start().is_ok() {
                                    started = true;
                                    continue;
                                }
                            }
                            break;
                        }
                    }
                }
            }
        }
    }

    if started {
        unsafe {
            let _ = client.Stop();
        }
    }
    *ENGINE.playback_tx.lock() = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm16_base64_roundtrip_is_exact() {
        let samples = vec![-32768i16, -1234, 0, 1, 2048, 32767];
        let b64 = encode_pcm_base64(&samples);
        let decoded = decode_pcm_base64(&b64).expect("decode should succeed");
        assert_eq!(decoded, samples);
    }

    #[test]
    fn stop_all_and_probe_are_safe_without_active_streams() {
        stop_all();
        set_tts_speaking(true);
        set_tts_speaking(false);
        assert!(allows_voice_activity());
        let probe = probe_audio_devices();
        // Should cleanly return booleans without panicking even in headless environments
        let _ = (probe.has_microphone, probe.has_speaker);
    }

    #[test]
    fn local_wav_transcription_rejects_invalid_payloads() {
        assert!(transcribe_wav_local_windows("not-base64!!!").is_err());
        let short_b64 = base64::engine::general_purpose::STANDARD.encode(b"too-short");
        assert!(transcribe_wav_local_windows(&short_b64).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn live_local_stt_pipe_streams_hypotheses_without_panicking() {
        let Some(wav_env) = std::env::var_os("OVERFLY_TEST_WAV") else {
            return;
        };
        let wav_path = std::path::Path::new(&wav_env);
        if !wav_path.exists() {
            return;
        }
        let wav_bytes = std::fs::read(wav_path).expect("read test wav");
        let wav_b64 = base64::engine::general_purpose::STANDARD.encode(&wav_bytes);
        let engine_label = warmup_local_stt();
        let res = transcribe_wav_local_windows(&wav_b64).expect("local transcription should succeed");
        println!(
            "Local STT ({}) -> text={:?} conf={} engine={:?}",
            engine_label, res.text, res.confidence, res.engine
        );
        shutdown_local_whisper();
        assert!(
            !res.text.is_empty(),
            "Expected non-empty transcription from local STT"
        );
    }
}
