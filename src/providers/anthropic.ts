import { proxyProviderHttp } from "../bridge/tauriOverfly";
import type {
  AgentTurnMessage,
  ProviderAdapter,
  ProviderStepResponse,
  ToolCall,
} from "../types/provider";

function stripDataUrl(dataUrl: string): { mediaType: string; data: string } {
  const m = /^data:([^;]+);base64,(.+)$/.exec(dataUrl);
  if (m) return { mediaType: m[1], data: m[2] };
  return { mediaType: "image/jpeg", data: dataUrl };
}

function toAnthropicMessages(messages: AgentTurnMessage[]) {
  const out: Array<{ role: "user" | "assistant"; content: Array<Record<string, unknown>> }> = [];

  for (const m of messages) {
    if (m.role === "user") {
      const blocks: Array<Record<string, unknown>> = [];
      if (m.imageDataUrl) {
        const img = stripDataUrl(m.imageDataUrl);
        blocks.push({
          type: "image",
          source: { type: "base64", media_type: img.mediaType, data: img.data },
        });
      }
      if (m.text) blocks.push({ type: "text", text: m.text });
      out.push({ role: "user", content: blocks });
    } else if (m.role === "assistant") {
      const blocks: Array<Record<string, unknown>> = [];
      if (m.text) blocks.push({ type: "text", text: m.text });
      for (const tc of m.toolCalls ?? []) {
        blocks.push({ type: "tool_use", id: tc.id, name: tc.name, input: tc.args });
      }
      if (blocks.length > 0) out.push({ role: "assistant", content: blocks });
    } else if (m.role === "tool") {
      const toolContent: Array<Record<string, unknown>> = [{ type: "text", text: m.text ?? "ok" }];
      if (m.imageDataUrl) {
        const img = stripDataUrl(m.imageDataUrl);
        toolContent.push({
          type: "image",
          source: { type: "base64", media_type: img.mediaType, data: img.data },
        });
      }
      out.push({
        role: "user",
        content: [
          {
            type: "tool_result",
            tool_use_id: m.toolCallId ?? "tool_use",
            content: toolContent,
          },
        ],
      });
    }
  }
  return out;
}

export const anthropicProvider: ProviderAdapter = {
  id: "anthropic",
  label: "Anthropic Claude (Vision + Tools)",
  supportsLiveVoice: false,

  async step({ config, systemPrompt, messages, tools }): Promise<ProviderStepResponse> {
    if (!config.anthropicApiKey.trim()) {
      throw new Error("Anthropic API key is missing. Add it in Settings.");
    }
    const started = performance.now();
    const res = await proxyProviderHttp({
      url: "https://api.anthropic.com/v1/messages",
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "x-api-key": config.anthropicApiKey.trim(),
        "anthropic-version": "2023-06-01",
      },
      body: JSON.stringify({
        model: config.anthropicModel,
        max_tokens: 1024,
        system: systemPrompt,
        messages: toAnthropicMessages(messages),
        tools: tools.map((t) => ({
          name: t.name,
          description: t.description,
          input_schema: t.parameters,
        })),
      }),
    });

    if (res.status < 200 || res.status >= 300) {
      throw new Error(`Anthropic API ${res.status}: ${res.body.slice(0, 320)}`);
    }

    const parsed = JSON.parse(res.body) as {
      content?: Array<{
        type: string;
        text?: string;
        id?: string;
        name?: string;
        input?: Record<string, unknown>;
      }>;
    };

    const texts: string[] = [];
    const toolCalls: ToolCall[] = [];
    for (const block of parsed.content ?? []) {
      if (block.type === "text" && block.text) texts.push(block.text);
      if (block.type === "tool_use" && block.name) {
        toolCalls.push({
          id: block.id ?? `ant_${Date.now()}`,
          name: block.name,
          args: block.input ?? {},
        });
      }
    }

    return {
      text: texts.join("\n").trim(),
      toolCalls,
      latencyMs: Math.round(performance.now() - started),
    };
  },
};
