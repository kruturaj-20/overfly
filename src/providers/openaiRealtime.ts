import { voiceAllowsActivity } from "../bridge/tauriOverfly";
import type { ProviderConfig, ToolCall, ToolSchema } from "../types/provider";
import { safeJsonArgs } from "./openaiCompat";

function base64ToInt16(b64: string): Int16Array {
  const bin = atob(b64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  return new Int16Array(bytes.buffer, bytes.byteOffset, Math.floor(bytes.byteLength / 2));
}

function int16ToBase64(samples: Int16Array): string {
  const bytes = new Uint8Array(samples.buffer, samples.byteOffset, samples.byteLength);
  let bin = "";
  const step = 0x8000;
  for (let i = 0; i < bytes.length; i += step) {
    bin += String.fromCharCode(...bytes.subarray(i, i + step));
  }
  return btoa(bin);
}

/**
 * Clean linear resampler from Overfly's native 16 kHz WASAPI PCM16 stream up to
 * OpenAI Realtime's expected 24 kHz PCM16 mono stream (exact 3:2 ratio).
 */
export function upsample16kTo24kBase64(b64Pcm16k: string): string {
  const src = base64ToInt16(b64Pcm16k);
  if (src.length === 0) return "";
  const dstLen = Math.max(1, Math.round((src.length * 3) / 2));
  const dst = new Int16Array(dstLen);
  const ratio = (src.length - 1) / Math.max(1, dstLen - 1);
  for (let i = 0; i < dstLen; i++) {
    const pos = i * ratio;
    const i0 = Math.floor(pos);
    const i1 = Math.min(src.length - 1, i0 + 1);
    const frac = pos - i0;
    dst[i] = Math.round(src[i0] * (1 - frac) + src[i1] * frac);
  }
  return int16ToBase64(dst);
}

/**
 * OpenAI Realtime bidirectional audio + function-calling WebSocket session.
 * Streams 24 kHz PCM16 audio in/out with Server VAD, barge-in cancellation,
 * Whisper input transcription, and unified Overfly tool execution.
 */
export class OpenAiRealtimeSession {
  private ws: WebSocket | null = null;
  private ready = false;
  private transcriptBuf = "";

  isReady(): boolean {
    return this.ready && this.ws?.readyState === WebSocket.OPEN;
  }

  connect(params: {
    config: ProviderConfig;
    systemPrompt: string;
    tools: ToolSchema[];
    onAudioPcm24k: (base64Pcm: string) => void;
    onText: (text: string) => void;
    onInputTranscript?: (text: string) => void;
    onToolCalls: (calls: ToolCall[]) => void;
    onInterrupted: () => void;
    onStatus: (status: string) => void;
    onError: (err: string) => void;
    onClose?: (info: { code: number; reason: string; wasReady: boolean }) => void;
  }): void {
    const key = params.config.openaiApiKey.trim().replace(/^bearer\s+/i, "");
    if (!key) {
      params.onError("OpenAI API key is required for OpenAI Realtime Voice mode.");
      return;
    }

    const model = params.config.openaiRealtimeModel.trim() || "gpt-4o-realtime-preview";
    const wsUrl = `wss://api.openai.com/v1/realtime?model=${encodeURIComponent(model)}`;

    // Browser/WebView2 official subprotocol auth for OpenAI Realtime WebSockets
    const ws = new WebSocket(wsUrl, [
      "realtime",
      `openai-insecure-api-key.${key}`,
      "openai-beta.realtime-v1",
    ]);
    this.ws = ws;
    this.ready = false;
    this.transcriptBuf = "";
    let userClosed = false;
    params.onStatus(`Connecting to OpenAI Realtime (${model})...`);

    ws.onopen = () => {
      const update = {
        type: "session.update",
        session: {
          modalities: ["audio", "text"],
          instructions: params.systemPrompt,
          voice: "alloy",
          input_audio_format: "pcm16",
          output_audio_format: "pcm16",
          input_audio_transcription: { model: "whisper-1" },
          turn_detection: {
            type: "server_vad",
            threshold: 0.52,
            prefix_padding_ms: 280,
            silence_duration_ms: 560,
          },
          tools: params.tools.map((t) => ({
            type: "function",
            name: t.name,
            description: t.description,
            parameters: t.parameters,
          })),
          tool_choice: "auto",
        },
      };
      ws.send(JSON.stringify(update));
      params.onStatus("Awaiting OpenAI Realtime session...");
    };

    ws.onmessage = async (event) => {
      try {
        const raw =
          typeof event.data === "string"
            ? event.data
            : await (event.data as Blob).text();
        const msg = JSON.parse(raw) as Record<string, unknown>;
        const kind = String(msg.type ?? "");

        if (kind === "session.created" || kind === "session.updated") {
          if (!this.ready) {
            this.ready = true;
            params.onStatus("OpenAI Realtime voice live");
          }
          return;
        }

        if (kind === "input_audio_buffer.speech_started") {
          const allowed = await voiceAllowsActivity().catch(() => true);
          if (allowed) {
            params.onInterrupted();
          }
          return;
        }

        if (kind === "conversation.item.input_audio_transcription.completed") {
          const transcript = String(msg.transcript ?? "").trim();
          if (transcript) {
            params.onInputTranscript?.(transcript);
          }
          return;
        }

        if (kind === "response.audio.delta") {
          const delta = msg.delta;
          if (typeof delta === "string" && delta.length > 0) {
            params.onAudioPcm24k(delta);
          }
          return;
        }

        if (kind === "response.audio_transcript.delta") {
          if (typeof msg.delta === "string") {
            this.transcriptBuf += msg.delta;
          }
          return;
        }

        if (kind === "response.audio_transcript.done") {
          const finalText = String(msg.transcript ?? this.transcriptBuf).trim();
          this.transcriptBuf = "";
          if (finalText) {
            params.onText(finalText);
          }
          return;
        }

        if (kind === "response.function_call_arguments.done") {
          const name = String(msg.name ?? "").trim();
          const callId = String(msg.call_id ?? `oai_rt_${Date.now()}`);
          const args = safeJsonArgs(msg.arguments);
          if (name) {
            params.onToolCalls([{ id: callId, name, args }]);
          }
          return;
        }

        if (kind === "error") {
          const errObj = msg.error as { message?: string } | undefined;
          params.onError(errObj?.message || "OpenAI Realtime error");
        }
      } catch (err) {
        params.onError(err instanceof Error ? err.message : String(err));
      }
    };

    ws.onerror = () => {
      if (!userClosed && !this.ready) {
        window.setTimeout(() => {
          if (this.ws === ws && !this.ready && !userClosed) {
            params.onError("OpenAI Realtime WebSocket connection failed");
          }
        }, 250);
      } else if (!userClosed) {
        params.onError("OpenAI Realtime WebSocket error");
      }
    };
    ws.onclose = (ev) => {
      const wasReady = this.ready;
      this.ws = null;
      this.ready = false;
      if (userClosed) {
        params.onStatus("OpenAI Realtime session ended");
        return;
      }
      if (params.onClose) {
        params.onClose({ code: ev.code, reason: ev.reason || "", wasReady });
      } else {
        params.onStatus("OpenAI Realtime session ended");
      }
    };
    this.markUserClosed = () => {
      userClosed = true;
    };
  }

  private markUserClosed: (() => void) | null = null;

  sendAudioChunk16k(base64Pcm16k: string): void {
    if (!this.ready || this.ws?.readyState !== WebSocket.OPEN) return;
    const pcm24k = upsample16kTo24kBase64(base64Pcm16k);
    if (!pcm24k) return;
    this.ws.send(
      JSON.stringify({
        type: "input_audio_buffer.append",
        audio: pcm24k,
      }),
    );
  }

  sendToolResponse(responses: Array<{ id: string; name: string; output: string }>): void {
    if (this.ws?.readyState !== WebSocket.OPEN) return;
    for (const r of responses) {
      this.ws.send(
        JSON.stringify({
          type: "conversation.item.create",
          item: {
            type: "function_call_output",
            call_id: r.id,
            output: r.output,
          },
        }),
      );
    }
    this.ws.send(JSON.stringify({ type: "response.create" }));
  }

  close(): void {
    this.markUserClosed?.();
    this.markUserClosed = null;
    try {
      if (this.ws?.readyState === WebSocket.OPEN) {
        this.ws.send(JSON.stringify({ type: "response.cancel" }));
      }
    } catch {
      // ignore
    }
    this.ready = false;
    this.ws?.close(1000, "User stopped");
    this.ws = null;
  }
}
