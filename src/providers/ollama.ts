import { proxyProviderHttp, proxyProviderStream } from "../bridge/tauriOverfly";
import type {
  ProviderAdapter,
  ProviderStepResponse,
  ToolCall,
} from "../types/provider";
import {
  isOllamaCloudModel,
  pickBestAvailableModel,
  recoverTextToolCalls,
  safeJsonArgs,
} from "./openaiCompat";

function stripBase64(dataUrl: string): string {
  const idx = dataUrl.indexOf(",");
  return idx >= 0 ? dataUrl.slice(idx + 1) : dataUrl;
}

interface OllamaModelCaps {
  vision: boolean;
  tools: boolean;
}

const CAPS_CACHE = new Map<string, OllamaModelCaps>();

async function detectOllamaCaps(
  base: string,
  model: string,
  headers: Record<string, string>,
): Promise<OllamaModelCaps> {
  const key = `${base.toLowerCase()}::${model.toLowerCase()}`;
  const cached = CAPS_CACHE.get(key);
  if (cached) return cached;

  const fallback: OllamaModelCaps = {
    vision: /(vision|vl\b|llava|minicpm|gemma3|moondream|bakllava|qwen2\.5vl|qwen3-vl)/i.test(model),
    tools: true,
  };

  try {
    const res = await proxyProviderHttp({
      url: `${base}/api/show`,
      method: "POST",
      headers,
      body: JSON.stringify({ name: model }),
    });
    if (res.status >= 200 && res.status < 300) {
      const parsed = JSON.parse(res.body) as { capabilities?: string[] };
      if (Array.isArray(parsed.capabilities) && parsed.capabilities.length > 0) {
        const lower = parsed.capabilities.map((c) => c.toLowerCase());
        const caps: OllamaModelCaps = {
          vision: lower.includes("vision"),
          tools: lower.includes("tools"),
        };
        CAPS_CACHE.set(key, caps);
        return caps;
      }
    }
  } catch {
    // Use heuristic fallback if /api/show is unavailable
  }

  CAPS_CACHE.set(key, fallback);
  return fallback;
}

function stripThinkingTags(text: string): string {
  return text.replace(/<think>[\s\S]*?<\/think>/gi, "").trim();
}

async function findBestLocalOllamaModel(
  base: string,
  headers: Record<string, string>,
  excludeModel: string,
): Promise<string | null> {
  try {
    const res = await proxyProviderHttp({
      url: `${base}/api/tags`,
      method: "GET",
      headers,
    });
    if (res.status < 200 || res.status >= 300) return null;
    const parsed = JSON.parse(res.body) as {
      models?: Array<{ name?: string; model?: string; size?: number; remote_host?: string }>;
    };
    const locals = (parsed.models ?? [])
      .filter((m) => {
        const name = (m.name || m.model || "").trim();
        if (!name || name.toLowerCase() === excludeModel.toLowerCase()) return false;
        if (m.remote_host || isOllamaCloudModel(name)) return false;
        return (m.size ?? 0) > 10_000_000;
      })
      .map((m) => (m.name || m.model || "").trim());
    return locals.length > 0 ? pickBestAvailableModel(locals) : null;
  } catch {
    return null;
  }
}

export const ollamaProvider: ProviderAdapter = {
  id: "ollama",
  label: "Ollama (Local / Offline)",
  supportsLiveVoice: false,

  async step({ config, systemPrompt, messages, tools, onTextDelta }): Promise<ProviderStepResponse> {
    const started = performance.now();
    const base = config.ollamaBaseUrl.trim().replace(/\/+$/, "");
    const model = config.ollamaModel.trim();
    if (!base) {
      throw new Error("Ollama base URL is empty. Set it to http://127.0.0.1:11434 in Settings.");
    }
    if (!model) {
      throw new Error("No Ollama model selected. Open Settings and click 'Test & fetch models'.");
    }

    const headers: Record<string, string> = { "Content-Type": "application/json" };
    if (config.ollamaApiKey.trim()) {
      headers.Authorization = `Bearer ${config.ollamaApiKey.trim()}`;
    }

    let activeModel = model;
    const caps = await detectOllamaCaps(base, activeModel, headers);
    let includeImages = caps.vision;
    let includeTools = caps.tools && tools.length > 0;

    const buildMessages = (withImages: boolean, withTools: boolean) => {
      let sysContent = systemPrompt;
      if (!withTools && tools.length > 0) {
        const toolList = tools
          .map((t) => {
            const props = Object.keys(t.parameters?.properties ?? {}).join(", ");
            return `- ${t.name}(${props})`;
          })
          .join("\n");
        sysContent =
          `${systemPrompt}\n\n` +
          `To call a tool, respond ONLY with a single valid JSON object (use lowercase true/false, never Python True/False):\n` +
          `{"name": "<tool_name>", "arguments": { ... }}\nAvailable tools:\n${toolList}`;
      }
      const ollamaMsgs: Array<Record<string, unknown>> = [
        { role: "system", content: sysContent },
      ];
      for (const m of messages) {
        if (m.role === "user") {
          ollamaMsgs.push({
            role: "user",
            content:
              m.text ||
              (m.imageDataUrl && !withImages
                ? "[Screenshot omitted — text-only local model; use Open Windows, Installed Desktop Apps, UI Automation tree, and CDP DOM]"
                : ""),
            ...(withImages && m.imageDataUrl ? { images: [stripBase64(m.imageDataUrl)] } : {}),
          });
        } else if (m.role === "assistant") {
          ollamaMsgs.push({
            role: "assistant",
            content: m.text ?? "",
            ...(m.toolCalls?.length
              ? {
                  tool_calls: m.toolCalls.map((tc) => ({
                    function: { name: tc.name, arguments: tc.args },
                  })),
                }
              : {}),
          });
        } else if (m.role === "tool") {
          ollamaMsgs.push({
            role: "tool",
            content: m.text ?? "ok",
          });
          if (withImages && m.imageDataUrl) {
            ollamaMsgs.push({
              role: "user",
              content: "Observed screenshot attached.",
              images: [stripBase64(m.imageDataUrl)],
            });
          }
        }
      }
      return ollamaMsgs;
    };

    const wantStream = Boolean(onTextDelta);
    const sendChat = async (targetModel: string, withImages: boolean, withTools: boolean) => {
      // Ollama native tool-calling is substantially more reliable and faster with stream=false
      // (avoids Llama 3.1 / Qwen streaming tool calls as raw text prose).
      const useStream = wantStream && !(withTools && tools.length > 0);
      const payload: Record<string, unknown> = {
        model: targetModel,
        stream: useStream,
        options: {
          temperature: 0.2,
          num_ctx: 8192,
          num_predict: 1024,
        },
        messages: buildMessages(withImages, withTools),
      };
      if (withTools && tools.length > 0) {
        payload.tools = tools.map((t) => ({
          type: "function",
          function: {
            name: t.name,
            description: t.description,
            parameters: t.parameters,
          },
        }));
      }

      let rawContent = "";
      let ndjsonBuf = "";
      let sawNdjson = false;
      const streamedToolCalls: ToolCall[] = [];

      const feedNdjson = (chunk: string) => {
        ndjsonBuf += chunk;
        let nl = ndjsonBuf.indexOf("\n");
        while (nl !== -1) {
          const line = ndjsonBuf.slice(0, nl).trim();
          ndjsonBuf = ndjsonBuf.slice(nl + 1);
          nl = ndjsonBuf.indexOf("\n");
          if (!line) continue;
          try {
            const obj = JSON.parse(line) as {
              message?: {
                content?: string;
                tool_calls?: Array<{ function?: { name?: string; arguments?: unknown } }>;
              };
            };
            sawNdjson = true;
            if (typeof obj.message?.content === "string" && obj.message.content) {
              rawContent += obj.message.content;
              const visible = stripThinkingTags(rawContent);
              if (visible) onTextDelta?.(visible);
            }
            for (const tc of obj.message?.tool_calls ?? []) {
              if (tc.function?.name) {
                streamedToolCalls.push({
                  id: `ollama_${Date.now()}_${streamedToolCalls.length}`,
                  name: tc.function.name,
                  args: safeJsonArgs(tc.function.arguments),
                });
              }
            }
          } catch {
            // ignore incomplete line
          }
        }
      };

      const res = useStream
        ? await proxyProviderStream(
            {
              url: `${base}/api/chat`,
              method: "POST",
              headers,
              body: JSON.stringify(payload),
            },
            feedNdjson,
          )
        : await proxyProviderHttp({
            url: `${base}/api/chat`,
            method: "POST",
            headers,
            body: JSON.stringify(payload),
          });
      if (useStream && ndjsonBuf.trim()) feedNdjson("\n");
      return { res, sawNdjson, rawContent, streamedToolCalls };
    };

    let attempt = await sendChat(activeModel, includeImages, includeTools);

    // Fallback 0: paid Ollama :cloud model returned 402/401 — auto-switch to a free local model on disk!
    if (
      (attempt.res.status === 402 || (attempt.res.status === 401 && isOllamaCloudModel(activeModel)))
    ) {
      const localFallback = await findBestLocalOllamaModel(base, headers, activeModel);
      if (localFallback) {
        activeModel = localFallback;
        const localCaps = await detectOllamaCaps(base, activeModel, headers);
        includeImages = localCaps.vision;
        includeTools = localCaps.tools && tools.length > 0;
        attempt = await sendChat(activeModel, includeImages, includeTools);
      }
    }

    // Fallback 1: model rejected vision/images
    if (
      includeImages &&
      (attempt.res.status === 400 || attempt.res.status === 500) &&
      /(vision|image|mmproj|multimodal|does not support)/i.test(attempt.res.body)
    ) {
      includeImages = false;
      CAPS_CACHE.set(`${base.toLowerCase()}::${activeModel.toLowerCase()}`, {
        vision: false,
        tools: includeTools,
      });
      attempt = await sendChat(activeModel, includeImages, includeTools);
    }

    // Fallback 2: model does not support native Ollama tool calling
    if (
      includeTools &&
      attempt.res.status === 400 &&
      /(does not support tools|tool.*not supported|cannot use tools)/i.test(attempt.res.body)
    ) {
      includeTools = false;
      CAPS_CACHE.set(`${base.toLowerCase()}::${activeModel.toLowerCase()}`, {
        vision: includeImages,
        tools: false,
      });
      attempt = await sendChat(activeModel, includeImages, includeTools);
    }

    if (attempt.res.status < 200 || attempt.res.status >= 300) {
      const hint =
        attempt.res.status === 404
          ? " — Open Settings and click 'Test & fetch models' to pick an installed Ollama model."
          : attempt.res.status === 402
            ? " — This ':cloud' model requires paid Ollama Cloud credits. Switch to a free local model in Settings (e.g. llama3.1:8b or qwen2.5-coder:7b)."
            : "";
      throw new Error(`Ollama API ${attempt.res.status}: ${attempt.res.body.slice(0, 320)}${hint}`);
    }

    let rawContent = attempt.rawContent;
    let toolCalls: ToolCall[] = attempt.streamedToolCalls;

    if (!attempt.sawNdjson) {
      const parsed = JSON.parse(attempt.res.body) as {
        message?: {
          content?: string;
          tool_calls?: Array<{
            function?: { name: string; arguments?: unknown };
          }>;
        };
      };
      toolCalls = (parsed.message?.tool_calls ?? [])
        .filter((tc) => tc.function?.name)
        .map((tc, i) => ({
          id: `ollama_${Date.now()}_${i}`,
          name: tc.function!.name,
          args: safeJsonArgs(tc.function!.arguments),
        }));
      rawContent = parsed.message?.content ?? "";
    }

    let text = stripThinkingTags(rawContent);

    if (toolCalls.length === 0 && tools.length > 0) {
      const recovered = recoverTextToolCalls(rawContent, tools, "ollama_txt");
      if (recovered.length > 0) {
        toolCalls = recovered;
        text = "";
      }
    }

    return {
      text,
      toolCalls,
      latencyMs: Math.round(performance.now() - started),
    };
  },
};
