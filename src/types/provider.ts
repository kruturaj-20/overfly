import type { AgentMode, HudDock, HudMark, HudStyle, HudTheme, ProviderId } from "./overfly";

export type VoiceSttMode = "auto" | "groq" | "openai" | "custom" | "webspeech";

export interface ProviderConfig {
  provider: ProviderId;
  geminiApiKey: string;
  geminiModel: string;
  geminiLiveModel: string;
  openaiApiKey: string;
  openaiModel: string;
  openaiRealtimeModel: string;
  useOpenAiResponsesApi: boolean;
  anthropicApiKey: string;
  anthropicModel: string;
  ollamaBaseUrl: string;
  ollamaApiKey: string;
  ollamaModel: string;
  customPreset: string;
  customBaseUrl: string;
  customApiKey: string;
  customPresetKeys?: Record<string, string>;
  customModel: string;
  customAuthHeader: string;
  customAuthPrefix: string;
  customExtraHeaders: string;
  voiceSttMode: VoiceSttMode;
  voiceSttBaseUrl: string;
  voiceSttApiKey: string;
  voiceSttModel: string;
  handsFreeVoice: boolean;
  speakReplies: boolean;
  confirmRiskyActions: boolean;
  allowDeveloperTerminals: boolean;
  maxStepsPerTurn: number;
  liveFps: number;
  hudStyle: HudStyle;
  hudTheme: HudTheme;
  hudMark: HudMark;
  hudDock: HudDock;
}

export const DEFAULT_PROVIDER_CONFIG: ProviderConfig = {
  provider: "gemini",
  geminiApiKey: import.meta.env.VITE_GEMINI_API_KEY ?? "",
  geminiModel: "gemini-2.5-flash",
  geminiLiveModel: "gemini-2.5-flash-native-audio-preview-12-2025",
  openaiApiKey: import.meta.env.VITE_OPENAI_API_KEY ?? "",
  openaiModel: "gpt-4.1",
  openaiRealtimeModel: "gpt-4o-realtime-preview",
  useOpenAiResponsesApi: false,
  anthropicApiKey: import.meta.env.VITE_ANTHROPIC_API_KEY ?? "",
  anthropicModel: "claude-sonnet-4-20250514",
  ollamaBaseUrl: import.meta.env.VITE_OLLAMA_BASE_URL ?? "http://127.0.0.1:11434",
  ollamaApiKey: import.meta.env.VITE_OLLAMA_API_KEY ?? "",
  ollamaModel: "qwen2.5vl:7b",
  customPreset: "openrouter",
  customBaseUrl: import.meta.env.VITE_CUSTOM_BASE_URL ?? "https://openrouter.ai/api/v1",
  customApiKey: import.meta.env.VITE_CUSTOM_API_KEY ?? "",
  customPresetKeys: {},
  customModel: import.meta.env.VITE_CUSTOM_MODEL ?? "google/gemini-2.5-flash",
  customAuthHeader: "Authorization",
  customAuthPrefix: "Bearer ",
  customExtraHeaders: "",
  voiceSttMode: "auto",
  voiceSttBaseUrl: "",
  voiceSttApiKey: "",
  voiceSttModel: "",
  handsFreeVoice: false,
  speakReplies: false,
  confirmRiskyActions: true,
  allowDeveloperTerminals: false,
  maxStepsPerTurn: 18,
  liveFps: 1,
  hudStyle: "companion",
  hudTheme: "raycast",
  hudMark: "swift-horizon",
  hudDock: "bottom_center",
};

export interface ToolCall {
  id: string;
  name: string;
  args: Record<string, unknown>;
}

export interface AgentTurnMessage {
  role: "user" | "assistant" | "tool";
  text?: string;
  reasoningContent?: string;
  imageDataUrl?: string;
  toolCalls?: ToolCall[];
  toolCallId?: string;
  toolName?: string;
}

export interface ProviderStepResponse {
  text: string;
  reasoningContent?: string;
  toolCalls: ToolCall[];
  latencyMs: number;
}

export interface ToolSchema {
  name: string;
  description: string;
  parameters: {
    type: "object";
    properties: Record<string, Record<string, unknown>>;
    required?: string[];
  };
}

export interface ProviderAdapter {
  id: ProviderId;
  label: string;
  supportsLiveVoice: boolean;
  step(input: {
    config: ProviderConfig;
    mode: AgentMode;
    systemPrompt: string;
    messages: AgentTurnMessage[];
    tools: ToolSchema[];
    onTextDelta?: (accumulatedText: string) => void;
  }): Promise<ProviderStepResponse>;
}

/**
 * Scrubs API keys, Bearer tokens, and `?key=` query parameters from any error string or log
 * before rendering in the UI or copying diagnostics to the clipboard.
 */
export function redactSecrets(input: string): string {
  if (!input) return input;
  return input
    .replace(/([?&]key=)[^&\s"'<>)]+/gi, "$1[REDACTED]")
    .replace(/\b(Bearer\s+)[A-Za-z0-9._~+/=-]{8,}/gi, "$1[REDACTED]")
    .replace(/\b((?:x-api-key|x-goog-api-key|authorization)\s*[:=]\s*)[^\s,"'<>)]+/gi, "$1[REDACTED]")
    .replace(/\bAIza[0-9A-Za-z_-]{12,}\b/g, "[REDACTED_API_KEY]")
    .replace(/\b(sk-or-v1-|sk-ant-|sk-proj-|sk-|gsk_|xai-|fw_)[0-9A-Za-z_-]{10,}\b/g, "[REDACTED_API_KEY]");
}

export function hasAnyCloudApiKey(cfg: ProviderConfig): boolean {
  if (
    cfg.geminiApiKey.trim() ||
    cfg.openaiApiKey.trim() ||
    cfg.anthropicApiKey.trim() ||
    cfg.customApiKey.trim()
  ) {
    return true;
  }
  return Object.values(cfg.customPresetKeys ?? {}).some((v) => v.trim().length > 0);
}

export function isActiveProviderConfigured(
  cfg: ProviderConfig,
  ollamaReachable: boolean,
): boolean {
  switch (cfg.provider) {
    case "gemini":
      return cfg.geminiApiKey.trim().length > 0;
    case "openai":
      return cfg.openaiApiKey.trim().length > 0;
    case "anthropic":
      return cfg.anthropicApiKey.trim().length > 0;
    case "custom":
      return (
        cfg.customApiKey.trim().length > 0 ||
        Boolean(cfg.customPresetKeys?.[cfg.customPreset]?.trim()) ||
        /^https?:\/\/(127\.0\.0\.1|localhost|\[::1\])/i.test(cfg.customBaseUrl.trim())
      );
    case "ollama":
      return ollamaReachable || cfg.ollamaApiKey.trim().length > 0;
    default:
      return false;
  }
}
