import { proxyProviderHttp } from "../bridge/tauriOverfly";
import {
  redactSecrets,
  type AgentTurnMessage,
  type ProviderAdapter,
  type ProviderConfig,
  type ProviderStepResponse,
  type ToolCall,
  type ToolSchema,
} from "../types/provider";

function stripDataUrl(dataUrl: string): { mimeType: string; data: string } {
  const match = /^data:([^;]+);base64,(.+)$/.exec(dataUrl);
  if (match) {
    return { mimeType: match[1], data: match[2] };
  }
  return { mimeType: "image/jpeg", data: dataUrl };
}

/**
 * Gemini's generateContent and BidiGenerateContent (Live API) strictly reject
 * `parameters: { type: "object", properties: {} }` with empty `properties` (close 1007 / HTTP 400).
 * Omit `parameters` for zero-argument tools like `list_windows`, `clear`, `browser_inspect`, `browser_read`.
 */
function toGeminiFunctionDeclarations(tools: ToolSchema[]) {
  return tools.map((t) => {
    const props = t.parameters?.properties;
    const hasProps = Boolean(props && Object.keys(props).length > 0);
    return hasProps
      ? {
          name: t.name,
          description: t.description,
          parameters: t.parameters,
        }
      : {
          name: t.name,
          description: t.description,
        };
  });
}

function toGeminiContents(messages: AgentTurnMessage[]) {
  const contents: Array<{ role: string; parts: Array<Record<string, unknown>> }> = [];

  for (const m of messages) {
    if (m.role === "user") {
      const parts: Array<Record<string, unknown>> = [];
      if (m.text) parts.push({ text: m.text });
      if (m.imageDataUrl) {
        const img = stripDataUrl(m.imageDataUrl);
        parts.push({ inlineData: { mimeType: img.mimeType, data: img.data } });
      }
      contents.push({ role: "user", parts });
    } else if (m.role === "assistant") {
      const parts: Array<Record<string, unknown>> = [];
      if (m.text) parts.push({ text: m.text });
      for (const tc of m.toolCalls ?? []) {
        parts.push({ functionCall: { name: tc.name, args: tc.args } });
      }
      if (parts.length > 0) contents.push({ role: "model", parts });
    } else if (m.role === "tool") {
      const parts: Array<Record<string, unknown>> = [
        {
          functionResponse: {
            name: m.toolName ?? "tool",
            response: { output: m.text ?? "ok" },
          },
        },
      ];
      if (m.imageDataUrl) {
        const img = stripDataUrl(m.imageDataUrl);
        parts.push({ inlineData: { mimeType: img.mimeType, data: img.data } });
      }
      contents.push({ role: "user", parts });
    }
  }
  return contents;
}

/**
 * Builds the Gemini REST `generateContent` request using the `x-goog-api-key` HTTP header
 * (never placing the API key in the `?key=` URL query string).
 */
export function buildGeminiRestRequest(
  model: string,
  apiKey: string,
  body: Record<string, unknown>,
): {
  url: string;
  method: "POST";
  headers: Record<string, string>;
  body: string;
} {
  const cleanKey = apiKey.trim();
  const cleanModel = model.trim().replace(/^models\//, "");
  return {
    url: `https://generativelanguage.googleapis.com/v1beta/models/${encodeURIComponent(
      cleanModel,
    )}:generateContent`,
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "x-goog-api-key": cleanKey,
    },
    body: JSON.stringify(body),
  };
}

export const geminiProvider: ProviderAdapter = {
  id: "gemini",
  label: "Gemini (Vision + Live Voice)",
  supportsLiveVoice: true,

  async step({ config, systemPrompt, messages, tools }): Promise<ProviderStepResponse> {
    if (!config.geminiApiKey.trim()) {
      throw new Error("Gemini API key is missing. Add it in Settings.");
    }
    const started = performance.now();

    const body = {
      systemInstruction: { parts: [{ text: systemPrompt }] },
      contents: toGeminiContents(messages),
      tools: [
        {
          functionDeclarations: toGeminiFunctionDeclarations(tools),
        },
      ],
      generationConfig: { temperature: 0.2 },
    };

    const res = await proxyProviderHttp(
      buildGeminiRestRequest(config.geminiModel, config.geminiApiKey, body),
    );

    if (res.status < 200 || res.status >= 300) {
      throw new Error(redactSecrets(`Gemini API ${res.status}: ${res.body.slice(0, 320)}`));
    }

    const parsed = JSON.parse(res.body) as {
      candidates?: Array<{
        content?: {
          parts?: Array<{
            text?: string;
            functionCall?: { name: string; args?: Record<string, unknown> };
          }>;
        };
      }>;
    };

    const parts = parsed.candidates?.[0]?.content?.parts ?? [];
    const textParts: string[] = [];
    const toolCalls: ToolCall[] = [];
    let seq = 0;

    for (const p of parts) {
      if (p.text) textParts.push(p.text);
      if (p.functionCall) {
        toolCalls.push({
          id: `gem_${Date.now()}_${++seq}`,
          name: p.functionCall.name,
          args: p.functionCall.args ?? {},
        });
      }
    }

    return {
      text: textParts.join("\n").trim(),
      toolCalls,
      latencyMs: Math.round(performance.now() - started),
    };
  },
};

/**
 * Gemini Multimodal Live WebSocket session: streams 16kHz PCM mic audio + adaptive JPEG screen frames
 * and receives real-time voice audio + tool calls with barge-in interruption.
 */
export class GeminiLiveSession {
  private ws: WebSocket | null = null;
  private ready = false;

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
    onToolCallCancellation?: (ids: string[]) => void;
    onInterrupted: () => void;
    onStatus: (status: string) => void;
    onError: (err: string) => void;
    onClose?: (info: { code: number; reason: string; wasReady: boolean }) => void;
  }): void {
    const key = params.config.geminiApiKey.trim();
    if (!key) {
      params.onError("Gemini API key is required for Live Voice mode.");
      return;
    }
    const wsUrl = `wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key=${encodeURIComponent(
      key,
    )}`;

    const ws = new WebSocket(wsUrl);
    this.ws = ws;
    this.ready = false;
    let userClosed = false;
    params.onStatus("Connecting to Gemini Live...");

    ws.onopen = () => {
      const setup = {
        setup: {
          model: `models/${params.config.geminiLiveModel.replace(/^models\//, "")}`,
          generationConfig: {
            responseModalities: ["AUDIO"],
          },
          inputAudioTranscription: {},
          outputAudioTranscription: {},
          systemInstruction: {
            parts: [{ text: params.systemPrompt }],
          },
          tools: [
            {
              functionDeclarations: toGeminiFunctionDeclarations(params.tools),
            },
          ],
        },
      };
      ws.send(JSON.stringify(setup));
      params.onStatus("Awaiting Gemini Live setup...");
    };

    ws.onmessage = async (event) => {
      try {
        const text =
          typeof event.data === "string"
            ? event.data
            : await (event.data as Blob).text();
        const msg = JSON.parse(text) as {
          setupComplete?: unknown;
          serverContent?: {
            interrupted?: boolean;
            inputTranscription?: { text?: string };
            outputTranscription?: { text?: string };
            modelTurn?: {
              parts?: Array<{
                text?: string;
                inlineData?: { mimeType?: string; data?: string };
              }>;
            };
          };
          toolCall?: {
            functionCalls?: Array<{ id?: string; name: string; args?: Record<string, unknown> }>;
          };
          toolCallCancellation?: {
            ids?: string[];
          };
        };

        if (msg.setupComplete !== undefined) {
          this.ready = true;
          params.onStatus("Live voice + screen streaming");
          return;
        }

        if (msg.serverContent?.interrupted) {
          params.onInterrupted();
        }
        if (msg.toolCallCancellation?.ids?.length) {
          params.onToolCallCancellation?.(msg.toolCallCancellation.ids);
        }
        if (msg.serverContent?.inputTranscription?.text) {
          params.onInputTranscript?.(msg.serverContent.inputTranscription.text);
        }
        if (msg.serverContent?.outputTranscription?.text) {
          params.onText(msg.serverContent.outputTranscription.text);
        }
        for (const p of msg.serverContent?.modelTurn?.parts ?? []) {
          if (p.text) params.onText(p.text);
          if (p.inlineData?.data && p.inlineData.mimeType?.startsWith("audio/pcm")) {
            params.onAudioPcm24k(p.inlineData.data);
          }
        }
        if (msg.toolCall?.functionCalls?.length) {
          params.onToolCalls(
            msg.toolCall.functionCalls.map((fc, idx) => ({
              id: fc.id ?? `live_${Date.now()}_${idx}`,
              name: fc.name,
              args: fc.args ?? {},
            })),
          );
        }
      } catch (err) {
        params.onError(redactSecrets(err instanceof Error ? err.message : String(err)));
      }
    };

    ws.onerror = () => {
      if (!userClosed && !this.ready) {
        // Wait briefly for onclose to carry the real close code/reason; fallback if onclose didn't fire
        window.setTimeout(() => {
          if (this.ws === ws && !this.ready && !userClosed) {
            params.onError("Gemini Live WebSocket connection failed");
          }
        }, 250);
      } else if (!userClosed) {
        params.onError("Gemini Live WebSocket error");
      }
    };
    ws.onclose = (ev) => {
      const wasReady = this.ready;
      this.ws = null;
      this.ready = false;
      if (userClosed) {
        params.onStatus("Live session ended");
        return;
      }
      const safeReason = redactSecrets(ev.reason || "");
      if (params.onClose) {
        params.onClose({
          code: ev.code,
          reason: safeReason,
          wasReady,
        });
      } else {
        params.onStatus(
          safeReason ? `Live session ended (${ev.code}: ${safeReason})` : "Live session ended",
        );
      }
    };
    this.markUserClosed = () => {
      userClosed = true;
    };
  }

  private markUserClosed: (() => void) | null = null;

  sendAudioChunk(base64Pcm16k: string): void {
    if (!this.ready || this.ws?.readyState !== WebSocket.OPEN) return;
    this.ws.send(
      JSON.stringify({
        realtimeInput: {
          audio: { mimeType: "audio/pcm;rate=16000", data: base64Pcm16k },
        },
      }),
    );
  }

  sendVideoFrame(jpegDataUrl: string): void {
    if (!this.ready || this.ws?.readyState !== WebSocket.OPEN) return;
    const { mimeType, data } = stripDataUrl(jpegDataUrl);
    this.ws.send(
      JSON.stringify({
        realtimeInput: {
          video: { mimeType, data },
        },
      }),
    );
  }

  sendToolResponse(responses: Array<{ id: string; name: string; output: string }>): void {
    if (this.ws?.readyState !== WebSocket.OPEN) return;
    this.ws.send(
      JSON.stringify({
        toolResponse: {
          functionResponses: responses.map((r) => ({
            id: r.id,
            name: r.name,
            response: { output: r.output },
          })),
        },
      }),
    );
  }

  sendAudioStreamEnd(): void {
    if (!this.ready || this.ws?.readyState !== WebSocket.OPEN) return;
    try {
      this.ws.send(
        JSON.stringify({
          realtimeInput: {
            audioStreamEnd: true,
          },
        }),
      );
    } catch {
      // ignore socket closing races
    }
  }

  close(): void {
    this.markUserClosed?.();
    this.markUserClosed = null;
    this.sendAudioStreamEnd();
    this.ready = false;
    this.ws?.close(1000, "User stopped");
    this.ws = null;
  }
}
