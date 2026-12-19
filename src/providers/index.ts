import type { ProviderId } from "../types/overfly";
import type { ProviderAdapter } from "../types/provider";
import { anthropicProvider } from "./anthropic";
import { customProvider } from "./custom";
import { geminiProvider } from "./gemini";
import { ollamaProvider } from "./ollama";
import { openaiProvider } from "./openai";

export const PROVIDERS: Record<ProviderId, ProviderAdapter> = {
  gemini: geminiProvider,
  openai: openaiProvider,
  anthropic: anthropicProvider,
  ollama: ollamaProvider,
  custom: customProvider,
};

export const PROVIDER_LIST: ProviderAdapter[] = [
  geminiProvider,
  openaiProvider,
  anthropicProvider,
  customProvider,
  ollamaProvider,
];
