import type { ProviderAdapter, ProviderStepResponse } from "../types/provider";
import { callOpenAiCompatibleChat, parseExtraHeaders } from "./openaiCompat";

export interface CustomEndpointPreset {
  id: string;
  label: string;
  baseUrl: string;
  defaultModel: string;
  keyPlaceholder: string;
  keyOptional?: boolean;
}

export const CUSTOM_ENDPOINT_PRESETS: CustomEndpointPreset[] = [
  {
    id: "openrouter",
    label: "OpenRouter",
    baseUrl: "https://openrouter.ai/api/v1",
    defaultModel: "google/gemini-2.5-flash",
    keyPlaceholder: "sk-or-v1-...",
  },
  {
    id: "groq",
    label: "Groq",
    baseUrl: "https://api.groq.com/openai/v1",
    defaultModel: "llama-3.3-70b-versatile",
    keyPlaceholder: "gsk_...",
  },
  {
    id: "xai",
    label: "xAI (Grok)",
    baseUrl: "https://api.x.ai/v1",
    defaultModel: "grok-2-vision-latest",
    keyPlaceholder: "xai-...",
  },
  {
    id: "mistral",
    label: "Mistral",
    baseUrl: "https://api.mistral.ai/v1",
    defaultModel: "pixtral-large-latest",
    keyPlaceholder: "Mistral API key",
  },
  {
    id: "deepseek",
    label: "DeepSeek",
    baseUrl: "https://api.deepseek.com/v1",
    defaultModel: "deepseek-chat",
    keyPlaceholder: "sk-...",
  },
  {
    id: "together",
    label: "Together AI",
    baseUrl: "https://api.together.xyz/v1",
    defaultModel: "meta-llama/Llama-4-Scout-17B-16E-Instruct",
    keyPlaceholder: "Together API key",
  },
  {
    id: "fireworks",
    label: "Fireworks",
    baseUrl: "https://api.fireworks.ai/inference/v1",
    defaultModel: "accounts/fireworks/models/llama4-maverick-instruct-basic",
    keyPlaceholder: "fw_...",
  },
  {
    id: "lmstudio",
    label: "LM Studio",
    baseUrl: "http://127.0.0.1:1234/v1",
    defaultModel: "local-model",
    keyPlaceholder: "Optional (usually empty for local)",
    keyOptional: true,
  },
  {
    id: "custom",
    label: "Custom URL",
    baseUrl: "",
    defaultModel: "",
    keyPlaceholder: "Paste any API key (or leave blank if local)",
    keyOptional: true,
  },
];

export const customProvider: ProviderAdapter = {
  id: "custom",
  label: "Any AI API (OpenRouter, Groq, Grok, DeepSeek, Custom)",
  supportsLiveVoice: false,

  async step({ config, systemPrompt, messages, tools, onTextDelta }): Promise<ProviderStepResponse> {
    const preset = CUSTOM_ENDPOINT_PRESETS.find((p) => p.id === config.customPreset);
    const extraHeaders = parseExtraHeaders(config.customExtraHeaders);
    const isOpenRouter = config.customBaseUrl.toLowerCase().includes("openrouter.ai");
    if (isOpenRouter) {
      extraHeaders["HTTP-Referer"] ??= "https://overfly.app";
      extraHeaders["X-Title"] ??= "Overfly";
    }
    const isLocalUrl = /^https?:\/\/(localhost|127\.0\.0\.1|\[::1\])/i.test(
      config.customBaseUrl.trim(),
    );

    return callOpenAiCompatibleChat({
      providerLabel: preset && preset.id !== "custom" ? preset.label : "Custom AI",
      baseUrl: config.customBaseUrl,
      apiKey: config.customApiKey,
      model: config.customModel,
      requireApiKey: !isLocalUrl && !preset?.keyOptional,
      authHeader: config.customAuthHeader || "Authorization",
      authPrefix: config.customAuthPrefix ?? "Bearer ",
      extraHeaders,
      systemPrompt,
      messages,
      tools,
      onTextDelta,
    });
  },
};
