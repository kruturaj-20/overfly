import {
  isTauriRuntime,
  proxyProviderMultipart,
  subscribeVoiceEvents,
  voiceCancel,
  voiceSetTtsSpeaking,
  voiceStartContinuous,
  voiceStartUtterance,
  voiceStopUtterance,
  voiceTranscribeLocalWav,
} from "../bridge/tauriOverfly";
import type { ProviderConfig } from "../types/provider";

export interface ResolvedSttBackend {
  kind: "whisper" | "local_windows" | "webspeech";
  label: string;
  url?: string;
  apiKey?: string;
  model?: string;
}

let cachedLocalSttLabel = "Local Whisper / Windows Speech";

export function setDetectedLocalSttLabel(label: string): void {
  if (label.trim()) {
    cachedLocalSttLabel = label.trim();
  }
}

/**
 * Picks the fastest reliable Speech-to-Text backend for ANY configured AI provider:
 * - Reuses user's Groq key for sub-300ms `whisper-large-v3-turbo` automatically
 * - Reuses user's OpenAI key for `whisper-1` automatically
 * - Supports local Whisper servers (`whisper.cpp` / `faster-whisper` / LocalAI) with zero key
 * - Inside the Tauri desktop app, uses native Rust WASAPI 16 kHz capture + built-in offline
 *   Windows Speech Recognition (zero API key, avoids Edge WebView2's broken webkitSpeechRecognition)
 * - In plain browser preview only, falls back to Browser Web Speech API
 */
export function resolveSttBackend(config: ProviderConfig): ResolvedSttBackend {
  const mode = config.voiceSttMode;

  const groqKey =
    config.voiceSttApiKey.trim() ||
    (config.customPreset === "groq" || config.customApiKey.trim().startsWith("gsk_")
      ? config.customApiKey.trim()
      : "");

  const openaiKey = config.voiceSttApiKey.trim() || config.openaiApiKey.trim();

  if (mode === "webspeech") {
    return isTauriRuntime()
      ? { kind: "local_windows", label: cachedLocalSttLabel }
      : { kind: "webspeech", label: "Browser Web Speech" };
  }

  if (mode === "groq" || (mode === "auto" && groqKey)) {
    if (groqKey) {
      return {
        kind: "whisper",
        label: "Groq Whisper",
        url: "https://api.groq.com/openai/v1/audio/transcriptions",
        apiKey: groqKey,
        model: config.voiceSttModel.trim() || "whisper-large-v3-turbo",
      };
    }
  }

  if (mode === "openai" || (mode === "auto" && openaiKey)) {
    if (openaiKey) {
      return {
        kind: "whisper",
        label: "OpenAI Whisper",
        url: "https://api.openai.com/v1/audio/transcriptions",
        apiKey: openaiKey,
        model: config.voiceSttModel.trim() || "whisper-1",
      };
    }
  }

  if (mode === "custom" || (mode === "auto" && config.voiceSttBaseUrl.trim())) {
    const raw = config.voiceSttBaseUrl.trim().replace(/\/+$/, "");
    if (raw) {
      const url = /\/audio\/transcriptions$/i.test(raw) ? raw : `${raw}/audio/transcriptions`;
      return {
        kind: "whisper",
        label: "Custom Whisper",
        url,
        apiKey: config.voiceSttApiKey.trim() || undefined,
        model: config.voiceSttModel.trim() || "whisper-1",
      };
    }
  }

  return isTauriRuntime()
    ? { kind: "local_windows", label: cachedLocalSttLabel }
    : { kind: "webspeech", label: "Browser Web Speech" };
}

export interface TranscriptMeta {
  confidence?: number;
  matchedCommand?: boolean;
  lowConfidence?: boolean;
}

export interface UniversalVoiceCallbacks {
  onLevel: (level: number) => void;
  onStatus: (status: string) => void;
  onInterimTranscript?: (text: string) => void;
  onTranscript: (
    text: string,
    latencyMs: number,
    backendLabel: string,
    meta?: TranscriptMeta,
  ) => void;
  onBargeIn?: () => void;
  onDeviceSwitched?: (role: string) => void;
  onError: (message: string) => void;
  onDone: () => void;
}

interface BrowserSpeechRecognition {
  lang: string;
  interimResults: boolean;
  continuous: boolean;
  onresult: ((ev: { results: ArrayLike<{ isFinal?: boolean; 0: { transcript: string } }> }) => void) | null;
  onerror: ((ev: { error: string }) => void) | null;
  onend: (() => void) | null;
  start: () => void;
  stop: () => void;
}

/**
 * Records voice with automatic Voice Activity Detection (VAD) + silence auto-stop,
 * transcribes via Groq/OpenAI/local Whisper (CORS-free via Rust) or Web Speech fallback.
 */
export class UniversalVoiceCapture {
  private stream: MediaStream | null = null;
  private ctx: AudioContext | null = null;
  private processor: ScriptProcessorNode | null = null;
  private recognition: BrowserSpeechRecognition | null = null;
  private chunks: Int16Array[] = [];
  private active = false;
  private continuous = false;
  private finishing = false;
  private interimInFlight = false;
  private nativeActive = false;
  private nativeUnlisten: (() => void) | null = null;
  private speechDetected = false;
  private lastVoiceMs = 0;
  private startedAtMs = 0;
  private config: ProviderConfig | null = null;
  private callbacks: UniversalVoiceCallbacks | null = null;

  isContinuous(): boolean {
    return this.continuous;
  }

  async start(
    config: ProviderConfig,
    callbacks: UniversalVoiceCallbacks,
    options?: { continuous?: boolean },
  ): Promise<void> {
    stopSpeaking();
    this.teardownNative();
    this.config = config;
    this.callbacks = callbacks;
    this.chunks = [];
    this.active = true;
    this.continuous = Boolean(options?.continuous);
    this.finishing = false;
    this.interimInFlight = false;
    this.nativeActive = false;
    this.speechDetected = false;
    this.startedAtMs = performance.now();
    this.lastVoiceMs = this.startedAtMs;

    const backend = resolveSttBackend(config);
    if (backend.kind === "webspeech") {
      this.startWebSpeech(callbacks, backend.label);
      return;
    }

    // Prefer native Rust WASAPI 16 kHz capture + COM background audio ducking + Adaptive VAD
    // (with automatic Bluetooth/USB headset hotplug recovery and optional hands-free continuous loop)
    if (isTauriRuntime()) {
      const useLiveLocalStt = backend.kind === "local_windows";
      try {
        const unlisten = await subscribeVoiceEvents({
          onLevel: (level) => {
            if (this.nativeActive) callbacks.onLevel(level);
          },
          onSpeechStarted: () => {
            if (this.nativeActive) {
              if (this.continuous) {
                stopSpeaking();
                callbacks.onBargeIn?.();
              }
              callbacks.onStatus(
                this.continuous
                  ? `Hands-free (${backend.label}) — hearing command...`
                  : `Listening (${backend.label}, WASAPI) — speaking...`,
              );
            }
          },
          onInterimText: (text) => {
            if (this.nativeActive && !this.finishing && text.trim()) {
              callbacks.onInterimTranscript?.(text.trim());
            }
          },
          onInterimWav: (wavBase64) => {
            if (
              !this.nativeActive ||
              this.finishing ||
              this.interimInFlight ||
              backend.kind !== "whisper" ||
              !backend.url
            ) {
              return;
            }
            this.interimInFlight = true;
            void this.transcribeInterimWhisperWav(wavBase64, backend, callbacks).finally(() => {
              this.interimInFlight = false;
            });
          },
          onDeviceSwitched: (role) => {
            if (this.nativeActive) {
              callbacks.onDeviceSwitched?.(role);
              callbacks.onStatus(`Switched active ${role} automatically`);
            }
          },
          onUtteranceReady: (payload) => {
            if (!this.nativeActive) return;
            if (this.continuous) {
              // Keep WASAPI mic hot across utterances!
              void this.transcribeWavBase64(payload.wav_base64, backend, callbacks, true);
              return;
            }
            if (this.finishing) return;
            this.nativeActive = false;
            this.active = false;
            this.finishing = true;
            this.teardownNative();
            callbacks.onLevel(0);
            void this.transcribeWavBase64(payload.wav_base64, backend, callbacks, false);
          },
          onUtteranceCancelled: (reason) => {
            if (!this.nativeActive) return;
            this.nativeActive = false;
            this.active = false;
            this.teardownNative();
            callbacks.onLevel(0);
            callbacks.onStatus(reason || "Listening cancelled");
            callbacks.onDone();
          },
          onError: (message) => {
            if (!this.nativeActive) return;
            this.nativeActive = false;
            this.active = false;
            this.teardownNative();
            callbacks.onLevel(0);
            callbacks.onError(message);
            callbacks.onDone();
          },
        });
        this.nativeUnlisten = unlisten;
        this.nativeActive = true;
        if (this.continuous) {
          await voiceStartContinuous(useLiveLocalStt);
          callbacks.onStatus(
            `Hands-free listening (${backend.label}, WASAPI) — speak anytime, click Mic or Esc to stop`,
          );
        } else {
          await voiceStartUtterance(useLiveLocalStt);
          callbacks.onStatus(`Listening (${backend.label}, WASAPI + ducking) — speak now...`);
        }
        return;
      } catch {
        // Fallback transparently to WebView2 WebAudio if native WASAPI mic is unavailable
        this.nativeActive = false;
        this.teardownNative();
      }
    }

    callbacks.onStatus(`Listening (${backend.label}) — speak now...`);
    this.stream = await navigator.mediaDevices.getUserMedia({
      audio: {
        channelCount: 1,
        sampleRate: 16000,
        echoCancellation: true,
        noiseSuppression: true,
        autoGainControl: true,
      },
    });
    const ctx = new AudioContext({ sampleRate: 16000 });
    if (ctx.state === "suspended") {
      await ctx.resume();
    }
    this.ctx = ctx;

    const source = ctx.createMediaStreamSource(this.stream);
    const proc = ctx.createScriptProcessor(2048, 1, 1);
    proc.onaudioprocess = (ev) => {
      if (!this.active || this.finishing) return;
      const input = ev.inputBuffer.getChannelData(0);
      let sumSq = 0;
      for (let i = 0; i < input.length; i++) sumSq += input[i] * input[i];
      const rms = Math.sqrt(sumSq / input.length);
      callbacks.onLevel(Math.min(1, rms * 7));

      const pcm = downsampleTo16k(input, ctx.sampleRate);
      this.chunks.push(pcm);

      const now = performance.now();
      if (rms > 0.018) {
        this.speechDetected = true;
        this.lastVoiceMs = now;
      }

      // Auto-finish after 1.35s of silence following detected speech, or 25s max capture
      const elapsed = now - this.startedAtMs;
      const silentFor = now - this.lastVoiceMs;
      if ((this.speechDetected && silentFor >= 1350 && elapsed >= 700) || elapsed >= 25_000) {
        void this.stopAndTranscribe();
      }
    };
    source.connect(proc);
    proc.connect(ctx.destination);
    this.processor = proc;
  }

  private startWebSpeech(callbacks: UniversalVoiceCallbacks, label: string): void {
    const win = window as unknown as {
      SpeechRecognition?: new () => BrowserSpeechRecognition;
      webkitSpeechRecognition?: new () => BrowserSpeechRecognition;
    };
    const Ctor = win.SpeechRecognition ?? win.webkitSpeechRecognition;
    if (!Ctor) {
      this.active = false;
      callbacks.onError(
        "No Whisper API key configured and Web Speech API is unavailable. Add a Groq/OpenAI key or local Whisper URL in Settings.",
      );
      callbacks.onDone();
      return;
    }

    const t0 = performance.now();
    const rec = new Ctor();
    rec.lang = navigator.language || "en-US";
    rec.interimResults = true;
    rec.continuous = false;
    let delivered = false;
    let hadError = false;

    rec.onresult = (ev) => {
      const finals: string[] = [];
      const interims: string[] = [];
      for (let i = 0; i < ev.results.length; i++) {
        const res = ev.results[i];
        const text = res?.[0]?.transcript?.trim();
        if (!text) continue;
        if (res.isFinal) finals.push(text);
        else interims.push(text);
      }
      const liveText = [...finals, ...interims].join(" ").trim();
      if (liveText && interims.length > 0) {
        callbacks.onInterimTranscript?.(liveText);
      }
      const finalTranscript = finals.join(" ").trim();
      if (finalTranscript) {
        delivered = true;
        callbacks.onTranscript(finalTranscript, Math.round(performance.now() - t0), label);
      }
    };
    rec.onerror = (ev) => {
      if (ev.error !== "aborted" && ev.error !== "no-speech") {
        hadError = true;
        const hint =
          ev.error === "network" || ev.error === "service-not-allowed"
            ? "Browser Web Speech service is blocked/unavailable here. Run the desktop app (uses offline Windows Speech) or add a Groq/OpenAI key in Settings."
            : `Speech recognition error: ${ev.error}`;
        callbacks.onError(hint);
      }
    };
    rec.onend = () => {
      this.recognition = null;
      if (this.continuous && this.active && !hadError) {
        // Auto-restart WebSpeech in continuous hands-free mode until user cancels
        window.setTimeout(() => {
          if (this.active && this.continuous) {
            this.startWebSpeech(callbacks, label);
          }
        }, 180);
        return;
      }
      this.active = false;
      callbacks.onLevel(0);
      if (!delivered && !hadError) {
        callbacks.onStatus("No speech detected");
      }
      callbacks.onDone();
    };

    this.recognition = rec;
    callbacks.onStatus(`Listening (${label}) — speak now...`);
    rec.start();
  }

  async stopAndTranscribe(): Promise<void> {
    if (!this.active || this.finishing) return;
    if (this.nativeActive) {
      await voiceStopUtterance().catch(() => {});
      return;
    }
    if (this.recognition) {
      this.recognition.stop();
      return;
    }
    this.finishing = true;
    this.active = false;
    this.teardownAudio();

    const callbacks = this.callbacks;
    const config = this.config;
    if (!callbacks || !config) return;

    callbacks.onLevel(0);
    const totalSamples = this.chunks.reduce((acc, c) => acc + c.length, 0);
    if (totalSamples < 3200) {
      callbacks.onStatus("Recording too short — cancelled");
      callbacks.onDone();
      return;
    }

    const backend = resolveSttBackend(config);
    const wavB64 = encodeWav16kBase64(this.chunks, totalSamples);
    this.chunks = [];
    await this.transcribeWavBase64(wavB64, backend, callbacks, false);
  }

  private async transcribeInterimWhisperWav(
    wavB64: string,
    backend: ResolvedSttBackend,
    callbacks: UniversalVoiceCallbacks,
  ): Promise<void> {
    if (backend.kind !== "whisper" || !backend.url) return;
    try {
      const headers: Record<string, string> = {};
      if (backend.apiKey) {
        headers.Authorization = `Bearer ${backend.apiKey}`;
      }
      const res = await proxyProviderMultipart({
        url: backend.url,
        headers,
        fields: {
          model: backend.model || "whisper-1",
          response_format: "json",
        },
        file_field: "file",
        file_name: "overfly_interim.wav",
        file_mime: "audio/wav",
        file_base64: wavB64,
      });
      if (res.status >= 200 && res.status < 300 && this.nativeActive && !this.finishing) {
        const parsed = JSON.parse(res.body) as { text?: string };
        const partial = (parsed.text ?? "").trim();
        if (partial) {
          callbacks.onInterimTranscript?.(partial);
        }
      }
    } catch {
      // Ignore transient interim Whisper errors; final transcription will still run
    }
  }

  private async transcribeWavBase64(
    wavB64: string,
    backend: ResolvedSttBackend,
    callbacks: UniversalVoiceCallbacks,
    keepOpen: boolean,
  ): Promise<void> {
    if (backend.kind !== "local_windows" && (backend.kind !== "whisper" || !backend.url)) {
      this.finishing = false;
      if (!keepOpen) callbacks.onDone();
      return;
    }

    callbacks.onStatus(`Transcribing via ${backend.label}...`);
    const t0 = performance.now();
    try {
      let transcript = "";
      let meta: TranscriptMeta | undefined;
      let resolvedLabel = backend.label;
      if (backend.kind === "local_windows") {
        const localRes = await voiceTranscribeLocalWav(wavB64);
        transcript = (localRes.text ?? "").trim();
        if (localRes.engine?.startsWith("local_whisper:")) {
          const modelName = localRes.engine.slice("local_whisper:".length) || "base.en";
          resolvedLabel = `Local Whisper (${modelName})`;
          setDetectedLocalSttLabel(resolvedLabel);
        }
        const lowConfidence = !localRes.matched_command && localRes.confidence < 0.62;
        meta = {
          confidence: localRes.confidence,
          matchedCommand: localRes.matched_command,
          lowConfidence,
        };
      } else {
        const headers: Record<string, string> = {};
        if (backend.apiKey) {
          headers.Authorization = `Bearer ${backend.apiKey}`;
        }
        const res = await proxyProviderMultipart({
          url: backend.url!,
          headers,
          fields: {
            model: backend.model || "whisper-1",
            response_format: "json",
          },
          file_field: "file",
          file_name: "overfly_voice.wav",
          file_mime: "audio/wav",
          file_base64: wavB64,
        });

        if (res.status < 200 || res.status >= 300) {
          throw new Error(`${backend.label} ${res.status}: ${res.body.slice(0, 240)}`);
        }
        const parsed = JSON.parse(res.body) as { text?: string };
        transcript = (parsed.text ?? "").trim();
      }

      if (!transcript) {
        if (!keepOpen) {
          callbacks.onStatus("Heard silence — try speaking again");
        }
      } else {
        callbacks.onTranscript(transcript, Math.round(performance.now() - t0), resolvedLabel, meta);
      }
    } catch (err) {
      callbacks.onError(err instanceof Error ? err.message : String(err));
    } finally {
      this.chunks = [];
      this.finishing = false;
      if (!keepOpen) {
        callbacks.onDone();
      } else if (this.nativeActive) {
        callbacks.onStatus(`Hands-free listening (${backend.label}, WASAPI) — ready for next command`);
      }
    }
  }

  cancel(): void {
    this.active = false;
    this.finishing = false;
    if (this.nativeActive) {
      this.nativeActive = false;
      this.teardownNative();
      void voiceCancel().catch(() => {});
    }
    if (this.recognition) {
      try {
        this.recognition.stop();
      } catch {
        // ignore
      }
      this.recognition = null;
    }
    this.teardownAudio();
    this.chunks = [];
    this.callbacks?.onLevel(0);
  }

  private teardownNative(): void {
    if (this.nativeUnlisten) {
      try {
        this.nativeUnlisten();
      } catch {
        // ignore
      }
      this.nativeUnlisten = null;
    }
  }

  private teardownAudio(): void {
    this.processor?.disconnect();
    this.processor = null;
    this.stream?.getTracks().forEach((t) => t.stop());
    this.stream = null;
    void this.ctx?.close();
    this.ctx = null;
  }
}

export function speakReply(text: string): void {
  if (typeof window === "undefined" || !("speechSynthesis" in window)) return;
  const clean = text.replace(/[`*_#]/g, "").trim();
  if (!clean) return;
  window.speechSynthesis.cancel();
  const utter = new SpeechSynthesisUtterance(clean.slice(0, 320));
  utter.rate = 1.08;
  utter.onstart = () => {
    void voiceSetTtsSpeaking(true).catch(() => {});
  };
  utter.onend = () => {
    void voiceSetTtsSpeaking(false).catch(() => {});
  };
  utter.onerror = () => {
    void voiceSetTtsSpeaking(false).catch(() => {});
  };
  void voiceSetTtsSpeaking(true).catch(() => {});
  window.speechSynthesis.speak(utter);
}

export function stopSpeaking(): void {
  void voiceSetTtsSpeaking(false).catch(() => {});
  if (typeof window !== "undefined" && "speechSynthesis" in window) {
    window.speechSynthesis.cancel();
  }
}

function downsampleTo16k(input: Float32Array, inputRate: number): Int16Array {
  const ratio = inputRate / 16000;
  const outLen = Math.max(1, Math.floor(input.length / ratio));
  const out = new Int16Array(outLen);
  for (let i = 0; i < outLen; i++) {
    const idx = Math.min(input.length - 1, Math.floor(i * ratio));
    const s = Math.max(-1, Math.min(1, input[idx]));
    out[i] = s < 0 ? Math.round(s * 0x8000) : Math.round(s * 0x7fff);
  }
  return out;
}

function encodeWav16kBase64(chunks: Int16Array[], totalSamples: number): string {
  const sampleRate = 16000;
  const dataBytes = totalSamples * 2;
  const buffer = new ArrayBuffer(44 + dataBytes);
  const view = new DataView(buffer);

  writeAscii(view, 0, "RIFF");
  view.setUint32(4, 36 + dataBytes, true);
  writeAscii(view, 8, "WAVE");
  writeAscii(view, 12, "fmt ");
  view.setUint32(16, 16, true); // PCM chunk size
  view.setUint16(20, 1, true); // PCM format
  view.setUint16(22, 1, true); // mono
  view.setUint32(24, sampleRate, true);
  view.setUint32(28, sampleRate * 2, true); // byte rate
  view.setUint16(32, 2, true); // block align
  view.setUint16(34, 16, true); // bits per sample
  writeAscii(view, 36, "data");
  view.setUint32(40, dataBytes, true);

  let offset = 44;
  for (const chunk of chunks) {
    for (let i = 0; i < chunk.length; i++) {
      view.setInt16(offset, chunk[i], true);
      offset += 2;
    }
  }

  const bytes = new Uint8Array(buffer);
  let binary = "";
  const step = 0x8000;
  for (let i = 0; i < bytes.length; i += step) {
    binary += String.fromCharCode(...bytes.subarray(i, i + step));
  }
  return btoa(binary);
}

function writeAscii(view: DataView, offset: number, str: string): void {
  for (let i = 0; i < str.length; i++) {
    view.setUint8(offset + i, str.charCodeAt(i));
  }
}
