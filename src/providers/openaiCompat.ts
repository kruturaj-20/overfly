import { proxyProviderHttp, proxyProviderStream } from "../bridge/tauriOverfly";
import type { ProviderId } from "../types/overfly";
import type {
  AgentTurnMessage,
  ProviderConfig,
  ProviderStepResponse,
  ToolCall,
  ToolSchema,
} from "../types/provider";

export function toOpenAiMessages(
  systemPrompt: string,
  messages: AgentTurnMessage[],
  includeImages = true,
) {
  const out: Array<Record<string, unknown>> = [{ role: "system", content: systemPrompt }];

  for (const m of messages) {
    if (m.role === "user") {
      if (!includeImages || !m.imageDataUrl) {
        out.push({
          role: "user",
          content: m.text || (m.imageDataUrl ? "[Screenshot omitted — text-only model; use UI Automation tree & window info]" : ""),
        });
      } else {
        const content: Array<Record<string, unknown>> = [];
        if (m.text) content.push({ type: "text", text: m.text });
        content.push({
          type: "image_url",
          image_url: { url: m.imageDataUrl, detail: "auto" },
        });
        out.push({ role: "user", content });
      }
    } else if (m.role === "assistant") {
      const msg: Record<string, unknown> = {
        role: "assistant",
        content: m.text ?? "",
      };
      if (m.reasoningContent) {
        // Required by DeepSeek Reasoner multi-turn tool calling
        msg.reasoning_content = m.reasoningContent;
      }
      if (m.toolCalls?.length) {
        msg.tool_calls = m.toolCalls.map((tc) => ({
          id: tc.id,
          type: "function",
          function: { name: tc.name, arguments: JSON.stringify(tc.args) },
        }));
      }
      out.push(msg);
    } else if (m.role === "tool") {
      out.push({
        role: "tool",
        tool_call_id: m.toolCallId ?? "tool_call",
        content: m.text ?? "ok",
      });
      if (includeImages && m.imageDataUrl) {
        out.push({
          role: "user",
          content: [
            { type: "text", text: "Latest observed screenshot:" },
            { type: "image_url", image_url: { url: m.imageDataUrl, detail: "auto" } },
          ],
        });
      }
    }
  }
  return out;
}

/**
 * Parses standard JSON and falls back cleanly to normalizing common local-LLM quirks
 * outside quoted strings (Python `True`/`False`/`None` literals and trailing commas).
 */
export function parseRelaxedJson(raw: string): unknown {
  const trimmed = raw.trim();
  if (!trimmed) throw new SyntaxError("Empty JSON input");
  try {
    return JSON.parse(trimmed);
  } catch {
    // Normalize Python booleans/None and trailing commas strictly outside double-quoted strings
    let out = "";
    let inString = false;
    let escaped = false;
    for (let i = 0; i < trimmed.length; i++) {
      const ch = trimmed[i];
      if (inString) {
        out += ch;
        if (escaped) {
          escaped = false;
        } else if (ch === "\\") {
          escaped = true;
        } else if (ch === "\"") {
          inString = false;
        }
        continue;
      }
      if (ch === "\"") {
        inString = true;
        out += ch;
        continue;
      }
      const prev = i > 0 ? trimmed[i - 1] : "";
      const prevIdent = /[A-Za-z0-9_$]/.test(prev);
      if (!prevIdent) {
        if (
          trimmed.startsWith("True", i) &&
          !/[A-Za-z0-9_$]/.test(trimmed[i + 4] ?? "")
        ) {
          out += "true";
          i += 3;
          continue;
        }
        if (
          trimmed.startsWith("False", i) &&
          !/[A-Za-z0-9_$]/.test(trimmed[i + 5] ?? "")
        ) {
          out += "false";
          i += 4;
          continue;
        }
        if (
          trimmed.startsWith("None", i) &&
          !/[A-Za-z0-9_$]/.test(trimmed[i + 4] ?? "")
        ) {
          out += "null";
          i += 3;
          continue;
        }
      }
      out += ch;
    }
    // Strip trailing commas before `}` or `]` outside strings
    const noTrailingCommas = out.replace(/,\s*([}\]])/g, "$1");
    return JSON.parse(noTrailingCommas);
  }
}

export function safeJsonArgs(raw: unknown): Record<string, unknown> {
  if (raw && typeof raw === "object" && !Array.isArray(raw)) {
    return raw as Record<string, unknown>;
  }
  if (typeof raw !== "string") return {};
  try {
    const parsed = parseRelaxedJson(raw);
    return parsed && typeof parsed === "object" && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : {};
  } catch {
    return {};
  }
}

export function resolveChatCompletionsUrl(baseUrl: string): string {
  const trimmed = baseUrl.trim().replace(/\/+$/, "");
  if (!trimmed) return "";
  if (/\/chat\/completions$/i.test(trimmed)) return trimmed;
  return `${trimmed}/chat/completions`;
}

export function resolveModelsUrl(baseUrl: string): string {
  const trimmed = baseUrl.trim().replace(/\/+$/, "");
  if (!trimmed) return "";
  const root = trimmed.replace(/\/chat\/completions$/i, "");
  if (/\/models$/i.test(root)) return root;
  return `${root}/models`;
}

export function parseExtraHeaders(raw: string): Record<string, string> {
  const trimmed = raw.trim();
  if (!trimmed) return {};
  try {
    const parsed = JSON.parse(trimmed);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const out: Record<string, string> = {};
    for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
      if (k.trim() && v !== undefined && v !== null) {
        out[k.trim()] = String(v);
      }
    }
    return out;
  } catch {
    throw new Error("Extra headers must be valid JSON (e.g. {\"X-Title\": \"Overfly\"}).");
  }
}

const KNOWN_TEXT_ONLY_MODEL_RE =
  /^(llama-3\.[123]-|llama3-|qwen\/qwen3-|qwen-qwq|openai\/gpt-oss-|moonshotai\/kimi-k2|deepseek-chat|deepseek-reasoner|mixtral-|gemma2-|groq\/compound|allam-)/i;
const GROQ_VISION_MODEL_RE = /(llama-4-(scout|maverick)|vision)/i;
const RUNTIME_TEXT_ONLY_MODELS = new Set<string>();

function isLikelyTextOnlyModel(baseUrl: string, model: string): boolean {
  const trimmed = model.trim();
  const baseLower = baseUrl.trim().toLowerCase();
  const cacheKey = `${baseLower}::${trimmed.toLowerCase()}`;
  if (RUNTIME_TEXT_ONLY_MODELS.has(cacheKey)) return true;
  // On Groq, almost all hosted models except Llama 4 Scout/Maverick reject array image content
  if (baseLower.includes("api.groq.com")) {
    return !GROQ_VISION_MODEL_RE.test(trimmed);
  }
  // Never assume text-only if model name explicitly signals vision/multimodal
  if (/(vision|vl\b|multimodal|llama-4|gpt-4o|gpt-4\.1|gpt-5|gemini|claude|pixtral|grok-2-vision)/i.test(trimmed)) {
    return false;
  }
  return KNOWN_TEXT_ONLY_MODEL_RE.test(trimmed);
}

function normalizeApiKey(rawKey: string): string {
  return rawKey
    .trim()
    .replace(/^["']+|["']+$/g, "")
    .replace(/^bearer\s+/i, "")
    .trim();
}

function normalizeAuthHeaderValue(headerName: string, rawPrefix: string | undefined, key: string): string {
  const isAuth = headerName.toLowerCase() === "authorization";
  let prefix = rawPrefix ?? (isAuth ? "Bearer " : "");
  if (isAuth) {
    const pTrim = prefix.trim();
    if (!pTrim || pTrim.toLowerCase() === "bearer") {
      prefix = "Bearer ";
    } else if (!/\s$/.test(prefix)) {
      prefix = `${pTrim} `;
    }
  }
  return `${prefix}${key}`;
}

function detectKeyEndpointMismatch(baseUrl: string, key: string): string | null {
  const url = baseUrl.toLowerCase();
  if (url.includes("openrouter.ai")) {
    if (key.startsWith("gsk_")) {
      return "Your API key starts with 'gsk_' (Groq), but OpenRouter is selected. Paste an OpenRouter 'sk-or-v1-...' key or click the Groq preset in Settings.";
    }
    if (key.startsWith("AIza")) {
      return "Your API key starts with 'AIza' (Google Gemini), but OpenRouter is selected. Switch provider to Gemini in Settings.";
    }
  }
  if (url.includes("api.groq.com")) {
    if (key.startsWith("sk-or-")) {
      return "Your API key starts with 'sk-or-' (OpenRouter), but Groq is selected. Click the OpenRouter preset in Settings.";
    }
    if (key.startsWith("AIza")) {
      return "Your API key starts with 'AIza' (Google Gemini), but Groq is selected. Switch provider to Gemini in Settings.";
    }
  }
  return null;
}

interface SseAccumulator {
  text: string;
  reasoning: string;
  toolCalls: Map<number, { id: string; name: string; argsBuf: string }>;
  buffer: string;
  sawSse: boolean;
}

function createSseAccumulator(): SseAccumulator {
  return {
    text: "",
    reasoning: "",
    toolCalls: new Map(),
    buffer: "",
    sawSse: false,
  };
}

function feedChatSseChunk(
  acc: SseAccumulator,
  chunk: string,
  onTextDelta?: (accumulatedText: string) => void,
): void {
  acc.buffer += chunk;
  let newlineIdx = acc.buffer.indexOf("\n");
  while (newlineIdx !== -1) {
    const line = acc.buffer.slice(0, newlineIdx).trim();
    acc.buffer = acc.buffer.slice(newlineIdx + 1);
    newlineIdx = acc.buffer.indexOf("\n");

    if (!line.startsWith("data:")) continue;
    acc.sawSse = true;
    const payload = line.slice(5).trim();
    if (!payload || payload === "[DONE]") continue;
    try {
      const parsed = JSON.parse(payload) as {
        choices?: Array<{
          delta?: {
            content?: string | null;
            reasoning_content?: string | null;
            tool_calls?: Array<{
              index?: number;
              id?: string;
              function?: { name?: string; arguments?: string };
            }>;
          };
        }>;
      };
      const delta = parsed.choices?.[0]?.delta;
      if (!delta) continue;
      if (typeof delta.reasoning_content === "string" && delta.reasoning_content) {
        acc.reasoning += delta.reasoning_content;
      }
      if (typeof delta.content === "string" && delta.content) {
        acc.text += delta.content;
        onTextDelta?.(acc.text);
      }
      for (const tc of delta.tool_calls ?? []) {
        const idx = typeof tc.index === "number" ? tc.index : 0;
        const entry = acc.toolCalls.get(idx) ?? {
          id: tc.id || `call_${Date.now()}_${idx}`,
          name: "",
          argsBuf: "",
        };
        if (tc.id) entry.id = tc.id;
        if (tc.function?.name) entry.name += tc.function.name;
        if (tc.function?.arguments) entry.argsBuf += tc.function.arguments;
        acc.toolCalls.set(idx, entry);
      }
    } catch {
      // Ignore partial or heartbeat SSE data frames
    }
  }
}

export async function callOpenAiCompatibleChat(params: {
  providerLabel: string;
  baseUrl: string;
  apiKey: string;
  model: string;
  requireApiKey?: boolean;
  authHeader?: string;
  authPrefix?: string;
  extraHeaders?: Record<string, string>;
  systemPrompt: string;
  messages: AgentTurnMessage[];
  tools: ToolSchema[];
  onTextDelta?: (accumulatedText: string) => void;
}): Promise<ProviderStepResponse> {
  // Upgrade accidental http:// on well-known HTTPS APIs so redirects never strip Authorization
  const normalizedBase = params.baseUrl
    .trim()
    .replace(/^http:\/\/(openrouter\.ai|api\.groq\.com|api\.openai\.com|api\.x\.ai|api\.mistral\.ai|api\.deepseek\.com)/i, "https://$1");
  const endpoint = resolveChatCompletionsUrl(normalizedBase);
  if (!endpoint) {
    throw new Error(`${params.providerLabel} Base URL is missing. Configure it in Settings.`);
  }
  const key = normalizeApiKey(params.apiKey);
  if (params.requireApiKey && !key) {
    throw new Error(`${params.providerLabel} API key is missing. Open Settings, paste your ${params.providerLabel} key, and click 'Test & fetch models'.`);
  }
  if (key) {
    const mismatch = detectKeyEndpointMismatch(endpoint, key);
    if (mismatch) {
      throw new Error(mismatch);
    }
  }
  if (!params.model.trim()) {
    throw new Error(`${params.providerLabel} model name is missing. Pick or enter a model in Settings.`);
  }

  const headers: Record<string, string> = {
    "Content-Type": "application/json",
    ...(params.extraHeaders ?? {}),
  };

  if (key) {
    const headerName = (params.authHeader || "Authorization").trim() || "Authorization";
    for (const existing of Object.keys(headers)) {
      if (existing.toLowerCase() === headerName.toLowerCase()) {
        delete headers[existing];
      }
    }
    headers[headerName] = normalizeAuthHeaderValue(headerName, params.authPrefix, key);
  }

  const started = performance.now();
  const wantStream = Boolean(params.onTextDelta);
  const buildPayload = (
    includeImages: boolean,
    includeTools: boolean,
    maxTokens = 1200,
    stream = wantStream,
  ) => {
    const payload: Record<string, unknown> = {
      model: params.model.trim(),
      temperature: 0.2,
      max_tokens: maxTokens,
      stream,
      messages: toOpenAiMessages(params.systemPrompt, params.messages, includeImages),
    };
    if (includeTools && params.tools.length > 0) {
      payload.tools = params.tools.map((t) => ({
        type: "function",
        function: {
          name: t.name,
          description: t.description,
          parameters: t.parameters,
        },
      }));
    }
    return payload;
  };

  const executeRequest = async (includeImages: boolean, includeTools: boolean, maxTokens: number) => {
    const acc = createSseAccumulator();
    const res = wantStream
      ? await proxyProviderStream(
          {
            url: endpoint,
            method: "POST",
            headers,
            body: JSON.stringify(buildPayload(includeImages, includeTools, maxTokens, true)),
          },
          (chunk) => feedChatSseChunk(acc, chunk, params.onTextDelta),
        )
      : await proxyProviderHttp({
          url: endpoint,
          method: "POST",
          headers,
          body: JSON.stringify(buildPayload(includeImages, includeTools, maxTokens, false)),
        });
    if (wantStream && acc.buffer.trim()) {
      feedChatSseChunk(acc, "\n", params.onTextDelta);
    }
    return { res, acc };
  };

  const cacheKey = `${normalizedBase.toLowerCase()}::${params.model.trim().toLowerCase()}`;
  let useImages = !isLikelyTextOnlyModel(normalizedBase, params.model);
  let useTools = true;
  let maxTokens = 1200;
  let { res, acc } = await executeRequest(useImages, useTools, maxTokens);

  // Automatic fallback 0: OpenRouter 402 credit cap ("can only afford N" tokens) -> auto-clamp & retry!
  if (res.status === 402) {
    const affordMatch = /can only afford\s+(\d+)/i.exec(res.body);
    if (affordMatch) {
      const affordable = Number(affordMatch[1]);
      if (Number.isFinite(affordable) && affordable >= 200) {
        maxTokens = Math.max(180, Math.min(maxTokens, affordable - 64));
        ({ res, acc } = await executeRequest(useImages, useTools, maxTokens));
      }
    }
  }

  // Automatic fallback 1: text-only models or payload-size/TPM rejections (400 / 413 / 422)
  if (
    useImages &&
    (res.status === 400 || res.status === 413 || res.status === 422) &&
    (res.status === 413 ||
      /(image|vision|multimodal|image_url|content.*string|must be a string|invalid type:\s*sequence|expected a string|unsupported.*type|media|too large|request too large|token.*limit)/i.test(
        res.body,
      ))
  ) {
    useImages = false;
    RUNTIME_TEXT_ONLY_MODELS.add(cacheKey);
    ({ res, acc } = await executeRequest(useImages, useTools, maxTokens));
  }

  // Automatic fallback 2: Groq / Llama `tool_use_failed` — first try recovering the intended tool
  // call from `failed_generation`, otherwise retry cleanly without tools.
  if (
    (res.status === 400 || res.status === 422) &&
    /(tool_use_failed|failed to call a function|does not support tools|tool.*not supported|function calling)/i.test(
      res.body,
    )
  ) {
    const recovered = tryRecoverFailedToolCalls(res.body, params.tools);
    if (recovered.length > 0) {
      return {
        text: "",
        toolCalls: recovered,
        latencyMs: Math.round(performance.now() - started),
      };
    }
    useTools = false;
    ({ res, acc } = await executeRequest(useImages, useTools, maxTokens));
  }

  if (res.status < 200 || res.status >= 300) {
    const hint =
      res.status === 402
        ? " — Out of credits on this paid model. Switch to a ':free' model on OpenRouter, OR switch Provider to 'Ollama (Local / Offline)' in Settings for 100% free local AI!"
        : res.status === 401
          ? ` — Open Settings, paste a valid ${params.providerLabel} API key, and click 'Test & fetch models'.`
          : res.status === 404 || /model_not_found/i.test(res.body)
            ? " — Open Settings and click 'Test & fetch models' to auto-select an available model for your account."
            : "";
    throw new Error(`${params.providerLabel} API ${res.status}: ${res.body.slice(0, 340)}${hint}`);
  }

  // If response streamed via SSE, return assembled deltas (including reasoning_content & streamed tool calls)
  if (acc.sawSse || (!res.body.trim().startsWith("{") && res.body.includes("data:"))) {
    if (!acc.sawSse) {
      feedChatSseChunk(acc, `${res.body}\n`);
    }
    let toolCalls: ToolCall[] = Array.from(acc.toolCalls.entries())
      .sort((a, b) => a[0] - b[0])
      .filter(([, tc]) => Boolean(tc.name))
      .map(([, tc]) => ({
        id: tc.id,
        name: tc.name,
        args: safeJsonArgs(tc.argsBuf || "{}"),
      }));
    let text = acc.text.trim();
    if (toolCalls.length === 0 && params.tools.length > 0 && text) {
      const recovered = recoverTextToolCalls(text, params.tools, "compat_txt");
      if (recovered.length > 0) {
        toolCalls = recovered;
        text = "";
      }
    }
    return {
      text,
      reasoningContent: acc.reasoning.trim() || undefined,
      toolCalls,
      latencyMs: Math.round(performance.now() - started),
    };
  }

  const parsed = JSON.parse(res.body) as {
    choices?: Array<{
      message?: {
        content?: string | Array<{ type?: string; text?: string }> | null;
        reasoning_content?: string | null;
        tool_calls?: Array<{
          id?: string;
          function?: { name: string; arguments: unknown };
        }>;
      };
    }>;
  };

  const msg = parsed.choices?.[0]?.message;
  let toolCalls: ToolCall[] = (msg?.tool_calls ?? [])
    .filter((tc) => Boolean(tc.function?.name))
    .map((tc, idx) => ({
      id: tc.id || `call_${Date.now()}_${idx}`,
      name: tc.function!.name,
      args: safeJsonArgs(tc.function!.arguments),
    }));

  let text = "";
  if (typeof msg?.content === "string") {
    text = msg.content.trim();
  } else if (Array.isArray(msg?.content)) {
    text = msg.content
      .map((part) => (typeof part.text === "string" ? part.text : ""))
      .join("\n")
      .trim();
  }

  if (toolCalls.length === 0 && params.tools.length > 0 && text) {
    const recovered = recoverTextToolCalls(text, params.tools, "compat_txt");
    if (recovered.length > 0) {
      toolCalls = recovered;
      text = "";
    }
  }

  return {
    text,
    reasoningContent:
      typeof msg?.reasoning_content === "string" && msg.reasoning_content.trim()
        ? msg.reasoning_content.trim()
        : undefined,
    toolCalls,
    latencyMs: Math.round(performance.now() - started),
  };
}

/**
 * Native OpenAI Responses API (`/v1/responses`) client with SSE streaming, vision images,
 * and function calling (recommended for `gpt-5`, `o3`, `o4-mini`, and `codex` models).
 */
export async function callOpenAiResponsesApi(params: {
  baseUrl?: string;
  apiKey: string;
  model: string;
  systemPrompt: string;
  messages: AgentTurnMessage[];
  tools: ToolSchema[];
  onTextDelta?: (accumulatedText: string) => void;
}): Promise<ProviderStepResponse> {
  const key = normalizeApiKey(params.apiKey);
  if (!key) {
    throw new Error("OpenAI API key is missing. Add it in Settings.");
  }
  const base = (params.baseUrl || "https://api.openai.com/v1").trim().replace(/\/+$/, "");
  const endpoint = /\/responses$/i.test(base) ? base : `${base}/responses`;
  const started = performance.now();

  const input: Array<Record<string, unknown>> = [];
  for (const m of params.messages) {
    if (m.role === "user") {
      const content: Array<Record<string, unknown>> = [];
      if (m.text) content.push({ type: "input_text", text: m.text });
      if (m.imageDataUrl) {
        content.push({ type: "input_image", image_url: m.imageDataUrl });
      }
      if (content.length > 0) {
        input.push({ role: "user", content });
      }
    } else if (m.role === "assistant") {
      if (m.text) {
        input.push({ role: "assistant", content: m.text });
      }
      for (const tc of m.toolCalls ?? []) {
        input.push({
          type: "function_call",
          call_id: tc.id,
          name: tc.name,
          arguments: JSON.stringify(tc.args),
        });
      }
    } else if (m.role === "tool") {
      input.push({
        type: "function_call_output",
        call_id: m.toolCallId ?? "call",
        output: m.text ?? "ok",
      });
      if (m.imageDataUrl) {
        input.push({
          role: "user",
          content: [
            { type: "input_text", text: "Latest observed screenshot:" },
            { type: "input_image", image_url: m.imageDataUrl },
          ],
        });
      }
    }
  }

  const wantStream = Boolean(params.onTextDelta);
  const body = {
    model: params.model.trim(),
    instructions: params.systemPrompt,
    input,
    tools: params.tools.map((t) => ({
      type: "function",
      name: t.name,
      description: t.description,
      parameters: t.parameters,
    })),
    max_output_tokens: 1400,
    stream: wantStream,
  };

  let streamedText = "";
  let sseBuf = "";
  let sawSse = false;
  const streamedCalls: ToolCall[] = [];
  let completedPayload: Record<string, unknown> | null = null;

  const handleSse = (chunk: string) => {
    sseBuf += chunk;
    let nl = sseBuf.indexOf("\n");
    while (nl !== -1) {
      const line = sseBuf.slice(0, nl).trim();
      sseBuf = sseBuf.slice(nl + 1);
      nl = sseBuf.indexOf("\n");
      if (!line.startsWith("data:")) continue;
      sawSse = true;
      const raw = line.slice(5).trim();
      if (!raw || raw === "[DONE]") continue;
      try {
        const ev = JSON.parse(raw) as Record<string, unknown>;
        const kind = String(ev.type ?? "");
        if (kind === "response.output_text.delta" && typeof ev.delta === "string") {
          streamedText += ev.delta;
          params.onTextDelta?.(streamedText);
        } else if (kind === "response.output_item.done" && ev.item && typeof ev.item === "object") {
          const item = ev.item as Record<string, unknown>;
          if (item.type === "function_call" && typeof item.name === "string") {
            streamedCalls.push({
              id: String(item.call_id ?? item.id ?? `resp_${Date.now()}_${streamedCalls.length}`),
              name: item.name,
              args: safeJsonArgs(item.arguments),
            });
          }
        } else if (kind === "response.completed" && ev.response && typeof ev.response === "object") {
          completedPayload = ev.response as Record<string, unknown>;
        }
      } catch {
        // ignore heartbeat/partial frames
      }
    }
  };

  const headers: Record<string, string> = {
    "Content-Type": "application/json",
    Authorization: `Bearer ${key}`,
  };
  const res = wantStream
    ? await proxyProviderStream(
        { url: endpoint, method: "POST", headers, body: JSON.stringify(body) },
        handleSse,
      )
    : await proxyProviderHttp({
        url: endpoint,
        method: "POST",
        headers,
        body: JSON.stringify(body),
      });
  if (wantStream && sseBuf.trim()) handleSse("\n");

  if (res.status < 200 || res.status >= 300) {
    throw new Error(`OpenAI Responses API ${res.status}: ${res.body.slice(0, 340)}`);
  }

  const finalObj =
    completedPayload ??
    (!sawSse && res.body.trim().startsWith("{")
      ? (JSON.parse(res.body) as Record<string, unknown>)
      : null);

  if (finalObj) {
    const outItems = Array.isArray(finalObj.output)
      ? (finalObj.output as Array<Record<string, unknown>>)
      : [];
    const textParts: string[] = [];
    const calls: ToolCall[] = [];
    for (const item of outItems) {
      if (item.type === "message" && Array.isArray(item.content)) {
        for (const c of item.content as Array<Record<string, unknown>>) {
          if (typeof c.text === "string") textParts.push(c.text);
        }
      } else if (item.type === "function_call" && typeof item.name === "string") {
        calls.push({
          id: String(item.call_id ?? item.id ?? `resp_${Date.now()}_${calls.length}`),
          name: item.name,
          args: safeJsonArgs(item.arguments),
        });
      }
    }
    return {
      text: (textParts.join("\n").trim() || streamedText.trim()),
      toolCalls: calls.length > 0 ? calls : streamedCalls,
      latencyMs: Math.round(performance.now() - started),
    };
  }

  return {
    text: streamedText.trim(),
    toolCalls: streamedCalls,
    latencyMs: Math.round(performance.now() - started),
  };
}

export interface DetectedKeyHint {
  provider: ProviderId;
  customPreset?: string;
  label: string;
}

export function detectProviderFromApiKey(rawKey: string): DetectedKeyHint | null {
  const key = normalizeApiKey(rawKey);
  if (key.length < 12) return null;
  if (key.startsWith("AIza")) {
    return { provider: "gemini", label: "Google Gemini" };
  }
  if (key.startsWith("sk-or-v1-") || key.startsWith("sk-or-")) {
    return { provider: "custom", customPreset: "openrouter", label: "OpenRouter" };
  }
  if (key.startsWith("sk-ant-")) {
    return { provider: "anthropic", label: "Anthropic Claude" };
  }
  if (key.startsWith("gsk_")) {
    return { provider: "custom", customPreset: "groq", label: "Groq" };
  }
  if (key.startsWith("xai-")) {
    return { provider: "custom", customPreset: "xai", label: "xAI (Grok)" };
  }
  if (key.startsWith("fw_")) {
    return { provider: "custom", customPreset: "fireworks", label: "Fireworks AI" };
  }
  if (key.startsWith("sk-proj-") || key.startsWith("sk-svcacct-")) {
    return { provider: "openai", label: "OpenAI" };
  }
  return null;
}

/**
 * Extracts balanced top-level `{...}` or `[...]` JSON substrings from mixed prose + JSON output,
 * properly respecting string literals and backslash escapes.
 */
function extractBalancedJsonBlocks(text: string): string[] {
  const blocks: string[] = [];
  let i = 0;
  while (i < text.length) {
    const ch = text[i];
    if (ch !== "{" && ch !== "[") {
      i++;
      continue;
    }
    const open = ch;
    const close = open === "{" ? "}" : "]";
    let depth = 0;
    let inStr = false;
    let esc = false;
    let end = -1;
    for (let j = i; j < text.length; j++) {
      const c = text[j];
      if (inStr) {
        if (esc) {
          esc = false;
        } else if (c === "\\") {
          esc = true;
        } else if (c === '"') {
          inStr = false;
        }
        continue;
      }
      if (c === '"') {
        inStr = true;
      } else if (c === open) {
        depth++;
      } else if (c === close) {
        depth--;
        if (depth === 0) {
          end = j;
          break;
        }
      }
    }
    if (end !== -1) {
      blocks.push(text.slice(i, end + 1));
      i = end + 1;
    } else {
      i++;
    }
  }
  return blocks;
}

/**
 * Recovers structured tool calls emitted as plain text by smaller local/free models
 * (supports fenced ```json blocks, `<tool_call>{...}</tool_call>`, `<function=name>{...}</function>`,
 * AND unfenced JSON objects/arrays preceded by prose like `Here is the JSON function call: {"name":"click","parameters":{...}}`).
 */
export function recoverTextToolCalls(
  rawText: string,
  allowedTools: ToolSchema[],
  idPrefix = "txt_call",
): ToolCall[] {
  const allowed = new Set(allowedTools.map((t) => t.name));
  const cleaned = rawText.replace(/<think>[\s\S]*?<\/think>/gi, "").trim();
  if (!cleaned || allowed.size === 0) return [];

  const out: ToolCall[] = [];
  const pushIfValid = (item: unknown) => {
    if (!item || typeof item !== "object" || Array.isArray(item)) return;
    const obj = item as Record<string, unknown>;
    const fn = (obj.function && typeof obj.function === "object"
      ? (obj.function as Record<string, unknown>)
      : obj) as Record<string, unknown>;
    const rawName =
      typeof fn.name === "string"
        ? fn.name
        : typeof obj.tool === "string"
          ? obj.tool
          : "";
    const name = rawName.trim();
    if (!name || !allowed.has(name)) return;
    const args = safeJsonArgs(fn.arguments ?? fn.parameters ?? fn.args ?? fn.input ?? {});
    out.push({
      id: `${idPrefix}_${Date.now()}_${out.length}`,
      name,
      args,
    });
  };

  // 1. Check `<function=name>{...}</function>` tags
  const fnTagRe = /<function=([a-zA-Z0-9_]+)\s*(?:>|\()([\s\S]*?)(?:<\/function>|\)\s*<\/function>)/g;
  let tagMatch: RegExpExecArray | null;
  while ((tagMatch = fnTagRe.exec(cleaned)) !== null) {
    const name = tagMatch[1]?.trim();
    if (name && allowed.has(name)) {
      out.push({
        id: `${idPrefix}_${Date.now()}_${out.length}`,
        name,
        args: safeJsonArgs(tagMatch[2]?.trim() || "{}"),
      });
    }
  }
  if (out.length > 0) return out;

  // 2. Collect candidates from ```json fences, <tool_call> tags, and any balanced JSON block in prose
  const candidates: string[] = [];
  const fenceRe = /```(?:json)?\s*([\s\S]*?)```/gi;
  let m: RegExpExecArray | null;
  while ((m = fenceRe.exec(cleaned)) !== null) {
    if (m[1]?.trim()) candidates.push(m[1].trim());
  }
  const toolTagRe = /<tool_call>\s*([\s\S]*?)\s*<\/tool_call>/gi;
  while ((m = toolTagRe.exec(cleaned)) !== null) {
    if (m[1]?.trim()) candidates.push(m[1].trim());
  }
  for (const block of extractBalancedJsonBlocks(cleaned)) {
    candidates.push(block);
  }

  for (const snippet of candidates) {
    try {
      const parsed = parseRelaxedJson(snippet);
      const items = Array.isArray(parsed) ? parsed : [parsed];
      for (const item of items) pushIfValid(item);
      if (out.length > 0) return out;
    } catch {
      // ignore non-JSON braces in prose
    }
  }
  return out;
}

/**
 * Recovers valid tool calls from Groq/Llama/Qwen `tool_use_failed` error payloads
 * (`failed_generation`: `<function=name>{...}</function>` or `<function=name({...})></function>`).
 */
function tryRecoverFailedToolCalls(body: string, allowedTools: ToolSchema[]): ToolCall[] {
  try {
    const parsed = JSON.parse(body) as { error?: { failed_generation?: string } };
    const raw = parsed?.error?.failed_generation;
    if (!raw || typeof raw !== "string") return [];
    return recoverTextToolCalls(raw, allowedTools, "recovered");
  } catch {
    return [];
  }
}

const NON_CHAT_MODEL_RE =
  /(whisper|tts|orpheus|prompt-guard|safeguard|llama-guard|embed|rerank|moderation|dall-e|imagen|veo|sora|transcribe|speech|audio-preview|allam|compound)/i;
const VISION_PREFERRED_RE =
  /(vision|vl\b|qwen3\.8|qwen2\.5vl|llava|pixtral|minicpm|gemma-?3|gemini-2\.5|gemini-2\.0|gpt-4\.1|gpt-4o|gpt-5|claude-sonnet|claude-3|grok-2-vision|llama-4)/i;
const STRONG_TOOL_CHAT_RE =
  /(llama-3\.3-70b|llama3\.1|qwen2\.5-coder|qwen\/qwen3|glm-5|gpt-oss-120b|kimi-k2|deepseek-chat|mistral-large|llama-3\.1-70b)/i;

export function isNonChatModel(modelId: string): boolean {
  return NON_CHAT_MODEL_RE.test(modelId.trim());
}

export function isOllamaCloudModel(modelId: string): boolean {
  return /:cloud$/i.test(modelId.trim());
}

export function rankChatModels(models: string[]): string[] {
  const unique = Array.from(new Set(models.filter(Boolean)));
  return unique.sort((a, b) => {
    const score = (id: string) => {
      if (NON_CHAT_MODEL_RE.test(id)) return 4;
      // Paid Ollama :cloud pointers must NEVER outrank free locally downloaded models
      if (isOllamaCloudModel(id)) return 3;
      if (VISION_PREFERRED_RE.test(id)) return 0;
      if (STRONG_TOOL_CHAT_RE.test(id)) {
        // Prefer 7b/8b+ models over tiny 1.5b/0.5b models for reliable tool calling
        return /:(0\.5|1|1\.5|2|3)b\b/i.test(id) ? 1.5 : 1;
      }
      return 2;
    };
    const diff = score(a) - score(b);
    return diff !== 0 ? diff : a.localeCompare(b);
  });
}

export function pickBestAvailableModel(models: string[]): string | null {
  const ranked = rankChatModels(models);
  return ranked.find((m) => !NON_CHAT_MODEL_RE.test(m)) ?? ranked[0] ?? null;
}

export interface FetchModelsResult {
  models: string[];
  message: string;
}

export async function fetchAvailableModels(config: ProviderConfig): Promise<FetchModelsResult> {
  if (config.provider === "ollama") {
    const base = config.ollamaBaseUrl.trim().replace(/\/+$/, "");
    if (!base) throw new Error("Ollama Base URL is empty.");
    const headers: Record<string, string> = {};
    if (config.ollamaApiKey.trim()) {
      headers.Authorization = `Bearer ${config.ollamaApiKey.trim()}`;
    }
    const res = await proxyProviderHttp({
      url: `${base}/api/tags`,
      method: "GET",
      headers,
    });
    if (res.status < 200 || res.status >= 300) {
      throw new Error(`Ollama ${res.status}: ${res.body.slice(0, 220)}`);
    }
    const parsed = JSON.parse(res.body) as {
      models?: Array<{ name?: string; model?: string; size?: number; remote_host?: string }>;
    };
    const entries = parsed.models ?? [];
    const localModels = entries
      .filter((m) => !m.remote_host && !isOllamaCloudModel(m.name || m.model || ""))
      .map((m) => m.name || m.model || "")
      .filter(Boolean);
    const cloudModels = entries
      .filter((m) => Boolean(m.remote_host) || isOllamaCloudModel(m.name || m.model || ""))
      .map((m) => m.name || m.model || "")
      .filter(Boolean);
    const models = [...localModels, ...cloudModels];
    return {
      models,
      message:
        localModels.length > 0
          ? `Connected to Ollama — found ${localModels.length} free local model(s)${cloudModels.length ? ` (+ ${cloudModels.length} paid :cloud)` : ""}.`
          : models.length > 0
            ? `Connected to Ollama — found ${models.length} model(s) (no offline local models yet; run \`ollama pull qwen2.5vl:7b\`).`
            : "Connected to Ollama, but no models are installed yet (run `ollama pull qwen2.5vl:7b`).",
    };
  }

  if (config.provider === "gemini") {
    const key = config.geminiApiKey.trim();
    if (!key) throw new Error("Enter your Gemini API key first.");
    const res = await proxyProviderHttp({
      url: "https://generativelanguage.googleapis.com/v1beta/models",
      method: "GET",
      headers: { "x-goog-api-key": key },
    });
    if (res.status < 200 || res.status >= 300) {
      throw new Error(`Gemini ${res.status}: ${res.body.slice(0, 220)}`);
    }
    const parsed = JSON.parse(res.body) as {
      models?: Array<{ name?: string; supportedGenerationMethods?: string[] }>;
    };
    const models = (parsed.models ?? [])
      .filter((m) => m.supportedGenerationMethods?.includes("generateContent"))
      .map((m) => (m.name ?? "").replace(/^models\//, ""))
      .filter(Boolean);
    return {
      models,
      message: `Connected to Gemini — ${models.length} model(s) available.`,
    };
  }

  if (config.provider === "anthropic") {
    const key = config.anthropicApiKey.trim();
    if (!key) throw new Error("Enter your Anthropic API key first.");
    const res = await proxyProviderHttp({
      url: "https://api.anthropic.com/v1/models",
      method: "GET",
      headers: {
        "x-api-key": key,
        "anthropic-version": "2023-06-01",
      },
    });
    if (res.status < 200 || res.status >= 300) {
      throw new Error(`Anthropic ${res.status}: ${res.body.slice(0, 220)}`);
    }
    const parsed = JSON.parse(res.body) as { data?: Array<{ id?: string }> };
    const models = (parsed.data ?? []).map((m) => m.id ?? "").filter(Boolean);
    return {
      models,
      message: `Connected to Anthropic — ${models.length} model(s) available.`,
    };
  }

  if (config.provider === "openai") {
    const key = config.openaiApiKey.trim();
    if (!key) throw new Error("Enter your OpenAI API key first.");
    const res = await proxyProviderHttp({
      url: "https://api.openai.com/v1/models",
      method: "GET",
      headers: {
        Authorization: `Bearer ${key}`,
      },
    });
    if (res.status < 200 || res.status >= 300) {
      throw new Error(`OpenAI ${res.status}: ${res.body.slice(0, 220)}`);
    }
    const parsed = JSON.parse(res.body) as { data?: Array<{ id?: string }> };
    const models = (parsed.data ?? [])
      .map((m) => m.id ?? "")
      .filter(Boolean)
      .sort();
    return {
      models,
      message: `Connected to OpenAI — ${models.length} model(s) available.`,
    };
  }

  // Universal / Custom OpenAI-compatible provider
  const normalizedBase = config.customBaseUrl
    .trim()
    .replace(/^http:\/\/(openrouter\.ai|api\.groq\.com|api\.openai\.com|api\.x\.ai|api\.mistral\.ai|api\.deepseek\.com)/i, "https://$1");
  const url = resolveModelsUrl(normalizedBase);
  if (!url) throw new Error("Enter an API Base URL first.");
  const headers: Record<string, string> = parseExtraHeaders(config.customExtraHeaders);
  const cleanKey = normalizeApiKey(config.customApiKey);
  if (cleanKey) {
    const mismatch = detectKeyEndpointMismatch(url, cleanKey);
    if (mismatch) throw new Error(mismatch);
    const headerName = (config.customAuthHeader || "Authorization").trim() || "Authorization";
    headers[headerName] = normalizeAuthHeaderValue(headerName, config.customAuthPrefix, cleanKey);
  }
  const res = await proxyProviderHttp({
    url,
    method: "GET",
    headers,
  });
  if (res.status < 200 || res.status >= 300) {
    throw new Error(`API ${res.status}: ${res.body.slice(0, 220)}`);
  }
  const parsed = JSON.parse(res.body) as {
    data?: Array<{ id?: string; name?: string }>;
    models?: Array<{ id?: string; name?: string }>;
  };
  const list = parsed.data ?? parsed.models ?? [];
  const models = list
    .map((m) => m.id || m.name || "")
    .filter(Boolean)
    .sort();
  return {
    models,
    message: `Connected — ${models.length} model(s) available.`,
  };
}

export interface AmbiguousProbeCandidate {
  provider: ProviderId;
  customPreset?: string;
  baseUrl?: string;
  defaultModel?: string;
  label: string;
}

export interface AmbiguousProbeMatch {
  candidate: AmbiguousProbeCandidate;
  models: string[];
  message: string;
}

/**
 * Probes a small set of ambiguous-prefix cloud providers in parallel (`GET /models`)
 * ONLY when a pasted key has no unique prefix (e.g. generic `sk-...` used by OpenAI & DeepSeek,
 * or raw alphanumeric keys used by Mistral & Together). Never runs for unmistakable prefixes.
 */
export async function probeAmbiguousCloudKey(
  rawKey: string,
  baseConfig: ProviderConfig,
  candidates: AmbiguousProbeCandidate[],
): Promise<AmbiguousProbeMatch | null> {
  const key = normalizeApiKey(rawKey);
  if (key.length < 12 || candidates.length === 0) return null;

  const attempts = candidates.map(async (candidate): Promise<AmbiguousProbeMatch> => {
    const testCfg: ProviderConfig = {
      ...baseConfig,
      provider: candidate.provider,
    };
    if (candidate.provider === "openai") {
      testCfg.openaiApiKey = key;
    } else if (candidate.provider === "gemini") {
      testCfg.geminiApiKey = key;
    } else if (candidate.provider === "anthropic") {
      testCfg.anthropicApiKey = key;
    } else if (candidate.provider === "custom") {
      testCfg.customPreset = candidate.customPreset ?? "custom";
      testCfg.customBaseUrl = candidate.baseUrl ?? "";
      testCfg.customApiKey = key;
      testCfg.customAuthHeader = "Authorization";
      testCfg.customAuthPrefix = "Bearer ";
      if (candidate.defaultModel) testCfg.customModel = candidate.defaultModel;
    }
    const res = await fetchAvailableModels(testCfg);
    return {
      candidate,
      models: res.models,
      message: `Detected ${candidate.label} — ${res.models.length} model(s) available.`,
    };
  });

  const settled = await Promise.allSettled(attempts);
  for (const r of settled) {
    if (r.status === "fulfilled" && r.value.models.length > 0) {
      return r.value;
    }
  }
  return null;
}
