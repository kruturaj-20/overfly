import {
  isTauriRuntime,
  subscribeVoiceEvents,
  voiceLiveInterruptPlayback,
  voiceLivePlayPcm24k,
  voiceLiveStart,
  voiceLiveStop,
} from "../bridge/tauriOverfly";

/**
 * Real-time microphone capture (16kHz 16-bit PCM mono) + 24kHz PCM playback queue
 * with instant barge-in cancellation when the user speaks or presses Escape.
 *
 * Uses native Windows WASAPI + COM background ducking + 1.5x RMS EchoGate inside
 * Tauri, with automatic WebAudio fallback for browser preview or headless hosts.
 */
export class LiveAudioEngine {
  private inputCtx: AudioContext | null = null;
  private outputCtx: AudioContext | null = null;
  private stream: MediaStream | null = null;
  private processor: ScriptProcessorNode | null = null;
  private nextPlayTime = 0;
  private activeSources = new Set<AudioBufferSourceNode>();
  private echoGateUntilMs = 0;
  private nativeMicActive = false;
  private nativeRenderFailed = false;
  private nativeUnlisten: (() => void) | null = null;

  async startMic(params: {
    onPcm16kChunk: (base64Pcm: string) => void;
    onLevel: (level: number) => void;
    onDeviceSwitched?: (role: string) => void;
  }): Promise<void> {
    this.stopMic();

    if (isTauriRuntime()) {
      try {
        const unlisten = await subscribeVoiceEvents({
          onLevel: (level) => {
            if (this.nativeMicActive) params.onLevel(level);
          },
          onLiveMicPcm: (pcmBase64) => {
            if (this.nativeMicActive) params.onPcm16kChunk(pcmBase64);
          },
          onDeviceSwitched: (role) => {
            if (this.nativeMicActive) params.onDeviceSwitched?.(role);
          },
        });
        this.nativeUnlisten = unlisten;
        this.nativeMicActive = true;
        await voiceLiveStart();
        return;
      } catch {
        this.nativeMicActive = false;
        this.teardownNativeListener();
      }
    }

    this.stream = await navigator.mediaDevices.getUserMedia({
      audio: {
        channelCount: 1,
        echoCancellation: true,
        noiseSuppression: true,
        autoGainControl: true,
      },
    });

    this.inputCtx = new AudioContext();
    if (this.inputCtx.state === "suspended") {
      await this.inputCtx.resume();
    }
    const source = this.inputCtx.createMediaStreamSource(this.stream);
    const processor = this.inputCtx.createScriptProcessor(4096, 1, 1);
    const nativeRate = this.inputCtx.sampleRate;

    processor.onaudioprocess = (ev) => {
      const floatSamples = ev.inputBuffer.getChannelData(0);
      let sumSq = 0;
      for (let i = 0; i < floatSamples.length; i++) {
        sumSq += floatSamples[i] * floatSamples[i];
      }
      const rms = Math.sqrt(sumSq / floatSamples.length);
      params.onLevel(Math.min(1, rms * 5));

      // Acoustic Echo Gate: block quiet speaker bleed while allowing deliberate loud human barge-in
      if (performance.now() < this.echoGateUntilMs && rms < 0.095) {
        return;
      }

      const pcm16 = downsampleTo16kPcm(floatSamples, nativeRate);
      params.onPcm16kChunk(int16ToBase64(pcm16));
    };

    source.connect(processor);
    processor.connect(this.inputCtx.destination);
    this.processor = processor;
  }

  playPcm24k(base64Pcm: string): void {
    if (isTauriRuntime() && !this.nativeRenderFailed) {
      void voiceLivePlayPcm24k(base64Pcm).catch(() => {
        this.nativeRenderFailed = true;
        this.playPcm24kWebAudio(base64Pcm);
      });
      return;
    }
    this.playPcm24kWebAudio(base64Pcm);
  }

  private playPcm24kWebAudio(base64Pcm: string): void {
    if (!this.outputCtx) {
      this.outputCtx = new AudioContext({ sampleRate: 24000 });
      this.nextPlayTime = this.outputCtx.currentTime;
    }
    if (this.outputCtx.state === "suspended") {
      void this.outputCtx.resume();
    }
    const bytes = base64ToUint8(base64Pcm);
    const samples = new Int16Array(bytes.buffer, bytes.byteOffset, Math.floor(bytes.byteLength / 2));
    if (samples.length === 0) return;
    const buffer = this.outputCtx.createBuffer(1, samples.length, 24000);
    const channel = buffer.getChannelData(0);
    for (let i = 0; i < samples.length; i++) {
      channel[i] = samples[i] / 32768;
    }

    const src = this.outputCtx.createBufferSource();
    src.buffer = buffer;
    src.connect(this.outputCtx.destination);
    const now = this.outputCtx.currentTime;
    const startAt = Math.max(now, this.nextPlayTime);
    src.start(startAt);
    this.nextPlayTime = startAt + buffer.duration;
    const remainingMs = Math.max(0, (this.nextPlayTime - now) * 1000);
    this.echoGateUntilMs = Math.max(this.echoGateUntilMs, performance.now() + remainingMs + 220);
    this.activeSources.add(src);
    src.onended = () => this.activeSources.delete(src);
  }

  interruptPlayback(): void {
    if (isTauriRuntime()) {
      void voiceLiveInterruptPlayback().catch(() => {});
    }
    for (const src of this.activeSources) {
      try {
        src.stop();
      } catch {
        // already stopped
      }
    }
    this.activeSources.clear();
    if (this.outputCtx) {
      this.nextPlayTime = this.outputCtx.currentTime;
    }
  }

  stopMic(): void {
    if (this.nativeMicActive) {
      this.nativeMicActive = false;
      this.teardownNativeListener();
      void voiceLiveStop().catch(() => {});
    }
    this.processor?.disconnect();
    this.processor = null;
    this.stream?.getTracks().forEach((t) => t.stop());
    this.stream = null;
    void this.inputCtx?.close();
    this.inputCtx = null;
  }

  dispose(): void {
    this.stopMic();
    this.interruptPlayback();
    if (isTauriRuntime()) {
      void voiceLiveStop().catch(() => {});
    }
    void this.outputCtx?.close();
    this.outputCtx = null;
  }

  private teardownNativeListener(): void {
    if (this.nativeUnlisten) {
      try {
        this.nativeUnlisten();
      } catch {
        // ignore
      }
      this.nativeUnlisten = null;
    }
  }
}

function downsampleTo16kPcm(input: Float32Array, inputRate: number): Int16Array {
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

function int16ToBase64(arr: Int16Array): string {
  const bytes = new Uint8Array(arr.buffer, arr.byteOffset, arr.byteLength);
  let bin = "";
  for (let i = 0; i < bytes.length; i++) {
    bin += String.fromCharCode(bytes[i]);
  }
  return btoa(bin);
}

function base64ToUint8(b64: string): Uint8Array {
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) {
    out[i] = bin.charCodeAt(i);
  }
  return out;
}
