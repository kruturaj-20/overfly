import type { ProviderAdapter, ProviderStepResponse } from "../types/provider";
import { callOpenAiCompatibleChat, callOpenAiResponsesApi } from "./openaiCompat";

const RESPONSES_API_PREFERRED_RE = /(^|\/)(gpt-5|o3|o4|codex)/i;

export const openaiProvider: ProviderAdapter = {
  id: "openai",
  label: "OpenAI (Vision + Realtime + Responses API)",
  supportsLiveVoice: true,

  async step({ config, systemPrompt, messages, tools, onTextDelta }): Promise<ProviderStepResponse> {
    if (config.useOpenAiResponsesApi || RESPONSES_API_PREFERRED_RE.test(config.openaiModel.trim())) {
      return callOpenAiResponsesApi({
        baseUrl: "https://api.openai.com/v1",
        apiKey: config.openaiApiKey,
        model: config.openaiModel,
        systemPrompt,
        messages,
        tools,
        onTextDelta,
      });
    }
    return callOpenAiCompatibleChat({
      providerLabel: "OpenAI",
      baseUrl: "https://api.openai.com/v1",
      apiKey: config.openaiApiKey,
      model: config.openaiModel,
      requireApiKey: true,
      systemPrompt,
      messages,
      tools,
      onTextDelta,
    });
  },
};
