import { CheckCircle2, Eye, EyeOff, Loader2, RefreshCw } from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";
import { CUSTOM_ENDPOINT_PRESETS, type CustomEndpointPreset } from "../providers/custom";
import {
  detectProviderFromApiKey,
  fetchAvailableModels,
  isNonChatModel,
  isOllamaCloudModel,
  pickBestAvailableModel,
  probeAmbiguousCloudKey,
  rankChatModels,
  type AmbiguousProbeCandidate,
  type DetectedKeyHint,
} from "../providers/openaiCompat";
import type { HudDock, HudMark, HudStyle, HudTheme } from "../types/overfly";
import type { ProviderConfig, VoiceSttMode } from "../types/provider";
import { resolveSttBackend } from "../voice/universalVoice";
import { MiniCompanionFace, OverflyMark } from "./OverflyMark";

interface SettingsDrawerProps {
  open: boolean;
  config: ProviderConfig;
  onChange: (next: ProviderConfig) => void;
  onClose: () => void;
}

type SettingsTab = "ai" | "appearance" | "voice";

interface CloudChipOption {
  id: string;
  label: string;
  kind: "native" | "preset";
  provider: ProviderConfig["provider"];
  presetId?: string;
}

const PRIMARY_CLOUD_CHIPS: CloudChipOption[] = [
  { id: "gemini", label: "Gemini", kind: "native", provider: "gemini" },
  { id: "openai", label: "OpenAI", kind: "native", provider: "openai" },
  { id: "anthropic", label: "Claude", kind: "native", provider: "anthropic" },
  { id: "openrouter", label: "OpenRouter", kind: "preset", provider: "custom", presetId: "openrouter" },
  { id: "groq", label: "Groq", kind: "preset", provider: "custom", presetId: "groq" },
  { id: "deepseek", label: "DeepSeek", kind: "preset", provider: "custom", presetId: "deepseek" },
  { id: "custom", label: "Custom URL", kind: "preset", provider: "custom", presetId: "custom" },
];

function buildConfigWithDetectedProvider(
  base: ProviderConfig,
  hint: DetectedKeyHint,
  rawKey: string,
): ProviderConfig {
  const key = rawKey.trim();
  const next: ProviderConfig = { ...base, provider: hint.provider };
  if (hint.provider === "gemini") {
    next.geminiApiKey = key;
  } else if (hint.provider === "openai") {
    next.openaiApiKey = key;
  } else if (hint.provider === "anthropic") {
    next.anthropicApiKey = key;
  } else if (hint.provider === "custom") {
    const preset = CUSTOM_ENDPOINT_PRESETS.find((p) => p.id === hint.customPreset);
    const presetId = preset?.id ?? "custom";
    next.customPreset = presetId;
    if (preset?.baseUrl) next.customBaseUrl = preset.baseUrl;
    if (preset?.defaultModel) next.customModel = preset.defaultModel;
    next.customApiKey = key;
    next.customAuthHeader = "Authorization";
    next.customAuthPrefix = "Bearer ";
    next.customPresetKeys = { ...(base.customPresetKeys ?? {}), [presetId]: key };
  }
  return next;
}

function getProviderDisplayName(cfg: ProviderConfig): string {
  if (cfg.provider === "gemini") return "Google Gemini";
  if (cfg.provider === "openai") return "OpenAI";
  if (cfg.provider === "anthropic") return "Anthropic Claude";
  if (cfg.provider === "ollama") return "Ollama (Local)";
  const preset = CUSTOM_ENDPOINT_PRESETS.find((p) => p.id === cfg.customPreset);
  return preset ? preset.label : "Custom URL";
}

function getModelForConfig(cfg: ProviderConfig): string {
  if (cfg.provider === "gemini") return cfg.geminiModel;
  if (cfg.provider === "openai") return cfg.openaiModel;
  if (cfg.provider === "anthropic") return cfg.anthropicModel;
  if (cfg.provider === "ollama") return cfg.ollamaModel;
  return cfg.customModel;
}

function withModelOnConfig(cfg: ProviderConfig, modelName: string): ProviderConfig {
  if (cfg.provider === "gemini") return { ...cfg, geminiModel: modelName };
  if (cfg.provider === "openai") return { ...cfg, openaiModel: modelName };
  if (cfg.provider === "anthropic") return { ...cfg, anthropicModel: modelName };
  if (cfg.provider === "ollama") return { ...cfg, ollamaModel: modelName };
  return { ...cfg, customModel: modelName };
}

export function SettingsDrawer({ open, config, onChange, onClose }: SettingsDrawerProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  const [tab, setTab] = useState<SettingsTab>("ai");
  const [showKey, setShowKey] = useState(false);
  const [showProviderPicker, setShowProviderPicker] = useState(false);
  const [fetching, setFetching] = useState(false);
  const [fetchedState, setFetchedState] = useState<{ key: string; models: string[] }>({
    key: "",
    models: [],
  });
  const [probeStatus, setProbeStatus] = useState<{ kind: "ok" | "err"; text: string } | null>(null);
  const lastCloudProviderRef = useRef<ProviderConfig["provider"]>(
    config.provider === "ollama" ? "gemini" : config.provider,
  );
  const providerSlotKey = `${config.provider}:${config.provider === "custom" ? config.customPreset : ""}`;
  const fetchedModels = fetchedState.key === providerSlotKey ? fetchedState.models : [];

  useEffect(() => {
    if (config.provider !== "ollama") {
      lastCloudProviderRef.current = config.provider;
    }
  }, [config.provider]);

  useEffect(() => {
    const dlg = dialogRef.current;
    if (!dlg) return;
    if (open && !dlg.open) {
      dlg.showModal();
    } else if (!open && dlg.open) {
      dlg.close();
    }
  }, [open]);

  const update = <K extends keyof ProviderConfig>(key: K, val: ProviderConfig[K]) => {
    onChange({ ...config, [key]: val });
  };

  const applyCustomPreset = (preset: CustomEndpointPreset) => {
    const presetKeys: Record<string, string> = { ...(config.customPresetKeys ?? {}) };
    if (config.customPreset && config.customApiKey.trim()) {
      presetKeys[config.customPreset] = config.customApiKey.trim();
    }
    const nextKey = presetKeys[preset.id] ?? "";
    const next: ProviderConfig = {
      ...config,
      provider: "custom",
      customPreset: preset.id,
      customPresetKeys: presetKeys,
      customApiKey: nextKey,
      customAuthHeader: "Authorization",
      customAuthPrefix: "Bearer ",
      customBaseUrl: preset.id === "custom" ? config.customBaseUrl : preset.baseUrl,
      customModel:
        preset.id === "custom" ? config.customModel : preset.defaultModel || config.customModel,
    };
    setProbeStatus(null);
    onChange(next);
  };

  const selectCloudChip = (chip: CloudChipOption) => {
    setProbeStatus(null);
    if (chip.kind === "native") {
      update("provider", chip.provider);
      return;
    }
    const preset = CUSTOM_ENDPOINT_PRESETS.find((p) => p.id === chip.presetId);
    if (preset) {
      applyCustomPreset(preset);
    } else {
      update("provider", "custom");
    }
  };

  const isLocalSource = config.provider === "ollama";

  const activeKeyValue =
    config.provider === "gemini"
      ? config.geminiApiKey
      : config.provider === "openai"
        ? config.openaiApiKey
        : config.provider === "anthropic"
          ? config.anthropicApiKey
          : config.provider === "custom"
            ? config.customApiKey
            : config.ollamaApiKey;

  const activeModelValue = getModelForConfig(config);
  const setActiveModel = (modelName: string) => onChange(withModelOnConfig(config, modelName));

  // Instant zero-click auto-switch whenever a pasted key matches an unmistakable prefix
  const handleCloudKeyInput = (rawVal: string) => {
    const hint = detectProviderFromApiKey(rawVal);
    if (hint) {
      const differs =
        hint.provider !== config.provider ||
        (hint.provider === "custom" && hint.customPreset !== config.customPreset);
      if (differs) {
        const switched = buildConfigWithDetectedProvider(config, hint, rawVal);
        setProbeStatus({
          kind: "ok",
          text: `Auto-detected ${hint.label} — click Connect to verify.`,
        });
        onChange(switched);
        return;
      }
    }

    if (config.provider === "gemini") update("geminiApiKey", rawVal);
    else if (config.provider === "openai") update("openaiApiKey", rawVal);
    else if (config.provider === "anthropic") update("anthropicApiKey", rawVal);
    else {
      onChange({
        ...config,
        customApiKey: rawVal,
        customPresetKeys: {
          ...(config.customPresetKeys ?? {}),
          [config.customPreset]: rawVal,
        },
      });
    }
  };

  const finalizeConnectedModels = (
    targetCfg: ProviderConfig,
    rawModels: string[],
    baseMessage: string,
  ) => {
    const ranked = rankChatModels(rawModels);
    const targetSlotKey = `${targetCfg.provider}:${targetCfg.provider === "custom" ? targetCfg.customPreset : ""}`;
    setFetchedState({ key: targetSlotKey, models: ranked });

    let finalCfg = targetCfg;
    let statusText = baseMessage;
    const current = getModelForConfig(targetCfg).trim();
    const shouldUpgradeOllamaCloud =
      targetCfg.provider === "ollama" &&
      isOllamaCloudModel(current) &&
      ranked.some((m) => !isOllamaCloudModel(m));

    if (
      ranked.length > 0 &&
      (!ranked.includes(current) || isNonChatModel(current) || shouldUpgradeOllamaCloud)
    ) {
      const preferred = pickBestAvailableModel(ranked);
      if (preferred) {
        finalCfg = withModelOnConfig(targetCfg, preferred);
        statusText = `Connected (${getProviderDisplayName(finalCfg)}) — selected '${preferred}'.`;
      }
    }
    onChange(finalCfg);
    setProbeStatus({ kind: "ok", text: statusText });
  };

  const handleConnectOrRefresh = async () => {
    setFetching(true);
    setProbeStatus(null);

    try {
      // If a prefixed key is in the box, guarantee we're on the matching provider first
      let workingCfg = config;
      if (!isLocalSource) {
        const hint = detectProviderFromApiKey(activeKeyValue);
        if (hint) {
          workingCfg = buildConfigWithDetectedProvider(config, hint, activeKeyValue);
        }
      }

      try {
        const result = await fetchAvailableModels(workingCfg);
        finalizeConnectedModels(workingCfg, result.models, result.message);
        return;
      } catch (primaryErr) {
        // Smart Connect fallback: ONLY for ambiguous-prefix cloud keys (generic `sk-...` or raw hex)
        // when the user hasn't explicitly configured a Custom URL.
        const trimmedKey = activeKeyValue.trim();
        const prefixHint = detectProviderFromApiKey(trimmedKey);
        const isManualCustomUrl =
          workingCfg.provider === "custom" &&
          workingCfg.customPreset === "custom" &&
          workingCfg.customBaseUrl.trim().length > 0;

        if (!isLocalSource && !prefixHint && !isManualCustomUrl && trimmedKey.length >= 12) {
          const deepseek = CUSTOM_ENDPOINT_PRESETS.find((p) => p.id === "deepseek");
          const mistral = CUSTOM_ENDPOINT_PRESETS.find((p) => p.id === "mistral");
          const together = CUSTOM_ENDPOINT_PRESETS.find((p) => p.id === "together");

          const allCandidates: AmbiguousProbeCandidate[] = trimmedKey.startsWith("sk-")
            ? [
                { provider: "openai", label: "OpenAI" },
                ...(deepseek
                  ? [
                      {
                        provider: "custom" as const,
                        customPreset: "deepseek",
                        baseUrl: deepseek.baseUrl,
                        defaultModel: deepseek.defaultModel,
                        label: "DeepSeek",
                      },
                    ]
                  : []),
              ]
            : [
                ...(mistral
                  ? [
                      {
                        provider: "custom" as const,
                        customPreset: "mistral",
                        baseUrl: mistral.baseUrl,
                        defaultModel: mistral.defaultModel,
                        label: "Mistral",
                      },
                    ]
                  : []),
                ...(together
                  ? [
                      {
                        provider: "custom" as const,
                        customPreset: "together",
                        baseUrl: together.baseUrl,
                        defaultModel: together.defaultModel,
                        label: "Together AI",
                      },
                    ]
                  : []),
              ];

          // Skip re-probing whichever provider just failed as primary
          const candidates = allCandidates.filter(
            (c) =>
              !(
                c.provider === workingCfg.provider &&
                (c.provider !== "custom" || c.customPreset === workingCfg.customPreset)
              ),
          );

          const match = await probeAmbiguousCloudKey(trimmedKey, workingCfg, candidates);
          if (match) {
            // Avoid leaving the pasted key stranded in the previously selected wrong provider slot
            const cleanedBase: ProviderConfig = { ...workingCfg };
            if (cleanedBase.provider === "gemini" && cleanedBase.geminiApiKey.trim() === trimmedKey) {
              cleanedBase.geminiApiKey = "";
            } else if (cleanedBase.provider === "openai" && cleanedBase.openaiApiKey.trim() === trimmedKey) {
              cleanedBase.openaiApiKey = "";
            } else if (
              cleanedBase.provider === "anthropic" &&
              cleanedBase.anthropicApiKey.trim() === trimmedKey
            ) {
              cleanedBase.anthropicApiKey = "";
            } else if (
              cleanedBase.provider === "custom" &&
              cleanedBase.customApiKey.trim() === trimmedKey
            ) {
              cleanedBase.customApiKey = "";
              if (cleanedBase.customPresetKeys && cleanedBase.customPreset) {
                const nextPresetKeys = { ...cleanedBase.customPresetKeys };
                delete nextPresetKeys[cleanedBase.customPreset];
                cleanedBase.customPresetKeys = nextPresetKeys;
              }
            }

            const matchedCfg = buildConfigWithDetectedProvider(
              cleanedBase,
              {
                provider: match.candidate.provider,
                customPreset: match.candidate.customPreset,
                label: match.candidate.label,
              },
              trimmedKey,
            );
            finalizeConnectedModels(matchedCfg, match.models, match.message);
            return;
          }
        }

        throw primaryErr;
      }
    } catch (err) {
      setFetchedState({ key: "", models: [] });
      const rawMsg = err instanceof Error ? err.message : String(err);
      const friendly =
        !isLocalSource && /401|403|unauthorized|invalid/i.test(rawMsg)
          ? `${rawMsg} — Click "Change" if this key belongs to a custom URL.`
          : rawMsg;
      setProbeStatus({ kind: "err", text: friendly });
    } finally {
      setFetching(false);
    }
  };

  const activeVoiceSummary =
    config.provider === "gemini" && config.voiceSttMode === "auto"
      ? "Gemini Live"
      : config.provider === "openai" && config.voiceSttMode === "auto" && config.openaiApiKey.trim()
        ? "OpenAI Realtime"
        : resolveSttBackend(config).label;

  const renderToggleRow = (
    checked: boolean,
    title: string,
    description: string,
    onToggle: () => void,
  ) => (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      className="switch-row"
      onClick={onToggle}
    >
      <span className="switch-copy">
        <span className="switch-title">{title}</span>
        <span className="switch-desc">{description}</span>
      </span>
      <span className={`toggle-track ${checked ? "is-on" : ""}`} aria-hidden="true">
        <span className="toggle-knob" />
      </span>
    </button>
  );

  const hudStyle = config.hudStyle ?? "companion";
  const hudTheme = config.hudTheme ?? "raycast";
  const hudMark = config.hudMark ?? "swift-horizon";
  const hudDock = config.hudDock ?? "bottom_center";
  const providerDisplay = getProviderDisplayName(config);
  const showCustomUrlField =
    !isLocalSource && config.provider === "custom" && config.customPreset === "custom";

  return (
    <dialog
      ref={dialogRef}
      className="overfly-dialog simple-settings-dialog"
      aria-labelledby={titleId}
      onClose={onClose}
    >
      <div className="simple-settings-shell">
        <header className="simple-settings-head">
          <div className="simple-settings-brand">
            <OverflyMark variant={hudMark} size={18} />
            <h1 id={titleId}>Settings</h1>
          </div>
          <button type="button" className="btn-run" onClick={onClose}>
            Done
          </button>
        </header>

        <div className="simple-settings-body">
          <nav className="simple-settings-nav" aria-label="Settings sections">
            <button
              type="button"
              className={`simple-nav-item ${tab === "ai" ? "is-active" : ""}`}
              onClick={() => setTab("ai")}
            >
              AI &amp; Models
            </button>
            <button
              type="button"
              className={`simple-nav-item ${tab === "appearance" ? "is-active" : ""}`}
              onClick={() => setTab("appearance")}
            >
              Appearance
            </button>
            <button
              type="button"
              className={`simple-nav-item ${tab === "voice" ? "is-active" : ""}`}
              onClick={() => setTab("voice")}
            >
              Voice &amp; Safety
            </button>

            <div className="simple-nav-shortcuts">
              <div>
                <strong>Alt+Space</strong> Open
              </div>
              <div>
                <strong>Alt+Shift+Space</strong> Voice
              </div>
              <div>
                <strong>Esc</strong> Stop anytime
              </div>
            </div>
          </nav>

          <section className="simple-settings-pane">
            {tab === "ai" && (
              <>
                <div className="pane-intro">
                  <h2>Connect your AI</h2>
                  <p>Use free local Ollama or paste any cloud API key — Overfly detects it automatically.</p>
                </div>

                <div className="source-seg" role="group" aria-label="AI source">
                  <button
                    type="button"
                    className={isLocalSource ? "is-active" : ""}
                    onClick={() => {
                      setProbeStatus(null);
                      update("provider", "ollama");
                    }}
                  >
                    Free Local (Ollama)
                  </button>
                  <button
                    type="button"
                    className={!isLocalSource ? "is-active" : ""}
                    onClick={() => {
                      setProbeStatus(null);
                      update(
                        "provider",
                        lastCloudProviderRef.current === "ollama"
                          ? "gemini"
                          : lastCloudProviderRef.current,
                      );
                    }}
                  >
                    Cloud API Key
                  </button>
                </div>

                {isLocalSource ? (
                  <>
                    <div className="field">
                      <span>Local model</span>
                      <div className="inline-action-row">
                        {fetchedModels.length > 0 ? (
                          <select
                            value={fetchedModels.includes(activeModelValue) ? activeModelValue : ""}
                            onChange={(e) => {
                              if (e.target.value) setActiveModel(e.target.value);
                            }}
                          >
                            {!fetchedModels.includes(activeModelValue) && (
                              <option value="">{activeModelValue || "Select local model..."}</option>
                            )}
                            {fetchedModels.map((m) => (
                              <option key={m} value={m}>
                                {m}
                              </option>
                            ))}
                          </select>
                        ) : (
                          <input
                            type="text"
                            value={config.ollamaModel}
                            onChange={(e) => update("ollamaModel", e.target.value)}
                            placeholder="e.g. llama3.1:8b or qwen2.5vl:7b"
                          />
                        )}
                        <button
                          type="button"
                          className="btn-run"
                          onClick={handleConnectOrRefresh}
                          disabled={fetching}
                        >
                          {fetching ? (
                            <Loader2 size={13} className="spin" aria-hidden="true" />
                          ) : (
                            <RefreshCw size={13} aria-hidden="true" />
                          )}
                          <span>{fetching ? "Checking" : "Refresh"}</span>
                        </button>
                      </div>
                    </div>

                    {probeStatus ? (
                      <div className={`probe-status ${probeStatus.kind === "ok" ? "is-ok" : "is-err"}`}>
                        {probeStatus.kind === "ok" && <CheckCircle2 size={13} aria-hidden="true" />}
                        <span>{probeStatus.text}</span>
                      </div>
                    ) : (
                      <div className="simple-status-hint">
                        <span className="status-dot-ok" aria-hidden="true" />
                        <span>Runs locally via Ollama ({config.ollamaBaseUrl}) · $0 usage cost</span>
                      </div>
                    )}

                    <details className="advanced-details">
                      <summary>Advanced local server &amp; limits</summary>
                      <div className="advanced-grid">
                        <label className="field">
                          <span>Ollama server URL</span>
                          <input
                            type="url"
                            value={config.ollamaBaseUrl}
                            onChange={(e) => update("ollamaBaseUrl", e.target.value)}
                          />
                        </label>
                        <label className="field">
                          <span>Model ID (manual override)</span>
                          <input
                            type="text"
                            value={config.ollamaModel}
                            onChange={(e) => update("ollamaModel", e.target.value)}
                          />
                        </label>
                        <label className="field">
                          <span>API key (optional — remote Ollama only)</span>
                          <div className="secret-input-wrap">
                            <input
                              type={showKey ? "text" : "password"}
                              value={config.ollamaApiKey}
                              onChange={(e) => update("ollamaApiKey", e.target.value)}
                              placeholder="Leave empty for local Ollama"
                              autoComplete="off"
                            />
                            <button
                              type="button"
                              className="secret-toggle"
                              onClick={() => setShowKey((s) => !s)}
                              aria-label={showKey ? "Hide API key" : "Show API key"}
                            >
                              {showKey ? <EyeOff size={14} /> : <Eye size={14} />}
                            </button>
                          </div>
                        </label>
                        <div className="field-row">
                          <label className="field">
                            <span>Max steps / turn</span>
                            <input
                              type="number"
                              min={1}
                              max={30}
                              value={config.maxStepsPerTurn}
                              onChange={(e) =>
                                update("maxStepsPerTurn", Math.max(1, Number(e.target.value) || 18))
                              }
                            />
                          </label>
                          <label className="field">
                            <span>Live stream FPS</span>
                            <input
                              type="number"
                              min={0.5}
                              max={4}
                              step={0.5}
                              value={config.liveFps}
                              onChange={(e) =>
                                update("liveFps", Math.min(4, Math.max(0.5, Number(e.target.value) || 1)))
                              }
                            />
                          </label>
                        </div>
                      </div>
                    </details>
                  </>
                ) : (
                  <>
                    {/* Compact detected-provider pill row — no 7-button wall by default */}
                    <div className="detected-provider-row">
                      <span className="detected-provider-pill">
                        <span
                          className={`status-dot-ok ${activeKeyValue.trim() ? "" : "is-idle"}`}
                          aria-hidden="true"
                        />
                        <span>{activeKeyValue.trim() ? providerDisplay : `Auto-detect (${providerDisplay})`}</span>
                      </span>
                      <button
                        type="button"
                        className="text-link-btn"
                        onClick={() => setShowProviderPicker((v) => !v)}
                      >
                        {showProviderPicker ? "Hide providers" : "Change"}
                      </button>
                    </div>

                    {showProviderPicker && (
                      <div className="preset-chips" role="group" aria-label="Cloud provider">
                        {PRIMARY_CLOUD_CHIPS.map((chip) => {
                          const isSelected =
                            chip.kind === "native"
                              ? config.provider === chip.provider
                              : config.provider === "custom" && config.customPreset === chip.presetId;
                          return (
                            <button
                              key={chip.id}
                              type="button"
                              className={`preset-chip ${isSelected ? "is-active" : ""}`}
                              onClick={() => selectCloudChip(chip)}
                            >
                              {chip.label}
                            </button>
                          );
                        })}
                      </div>
                    )}

                    {showCustomUrlField && (
                      <label className="field">
                        <span>Custom API Base URL</span>
                        <input
                          type="url"
                          value={config.customBaseUrl}
                          onChange={(e) => update("customBaseUrl", e.target.value)}
                          placeholder="https://your-gateway.example.com/v1"
                          autoComplete="off"
                        />
                      </label>
                    )}

                    <div className="field">
                      <span>API key</span>
                      <div className="inline-action-row">
                        <div className="secret-input-wrap flex-grow">
                          <input
                            type={showKey ? "text" : "password"}
                            value={activeKeyValue}
                            onChange={(e) => handleCloudKeyInput(e.target.value)}
                            onKeyDown={(e) => {
                              if (e.key === "Enter" && activeKeyValue.trim() && !fetching) {
                                e.preventDefault();
                                void handleConnectOrRefresh();
                              }
                            }}
                            placeholder="Paste any API key (Gemini, OpenAI, Claude, OpenRouter, Groq, DeepSeek)..."
                            autoComplete="off"
                          />
                          <button
                            type="button"
                            className="secret-toggle"
                            onClick={() => setShowKey((s) => !s)}
                            aria-label={showKey ? "Hide API key" : "Show API key"}
                          >
                            {showKey ? <EyeOff size={14} /> : <Eye size={14} />}
                          </button>
                        </div>
                        <button
                          type="button"
                          className="btn-run"
                          onClick={handleConnectOrRefresh}
                          disabled={fetching}
                        >
                          {fetching ? (
                            <Loader2 size={13} className="spin" aria-hidden="true" />
                          ) : (
                            <span>Connect</span>
                          )}
                        </button>
                      </div>
                    </div>

                    <label className="field">
                      <span>Model</span>
                      {fetchedModels.length > 0 ? (
                        <select
                          value={fetchedModels.includes(activeModelValue) ? activeModelValue : ""}
                          onChange={(e) => {
                            if (e.target.value) setActiveModel(e.target.value);
                          }}
                        >
                          {!fetchedModels.includes(activeModelValue) && (
                            <option value="">{activeModelValue || "Select a model..."}</option>
                          )}
                          {fetchedModels.map((m) => (
                            <option key={m} value={m}>
                              {m}
                            </option>
                          ))}
                        </select>
                      ) : (
                        <input
                          type="text"
                          value={activeModelValue}
                          onChange={(e) => setActiveModel(e.target.value)}
                          placeholder="Auto-selected on Connect..."
                          autoComplete="off"
                        />
                      )}
                    </label>

                    {probeStatus ? (
                      <div className={`probe-status ${probeStatus.kind === "ok" ? "is-ok" : "is-err"}`}>
                        {probeStatus.kind === "ok" && <CheckCircle2 size={13} aria-hidden="true" />}
                        <span>{probeStatus.text}</span>
                      </div>
                    ) : (
                      <div className="simple-status-hint">
                        <span>Auto-detects provider on paste or Connect · Encrypted with Windows DPAPI.</span>
                      </div>
                    )}

                    <details className="advanced-details">
                      <summary>Advanced connection, URL &amp; tuning</summary>
                      <div className="advanced-grid">
                        <div className="field">
                          <span>More OpenAI-compatible presets</span>
                          <div className="preset-chips">
                            {CUSTOM_ENDPOINT_PRESETS.filter(
                              (p) => !["openrouter", "groq", "deepseek", "custom"].includes(p.id),
                            ).map((preset) => (
                              <button
                                key={preset.id}
                                type="button"
                                className={`preset-chip ${
                                  config.provider === "custom" && config.customPreset === preset.id
                                    ? "is-active"
                                    : ""
                                }`}
                                onClick={() => applyCustomPreset(preset)}
                              >
                                {preset.label}
                              </button>
                            ))}
                          </div>
                        </div>

                        {config.provider === "custom" && (
                          <>
                            <label className="field">
                              <span>API Base URL</span>
                              <input
                                type="url"
                                value={config.customBaseUrl}
                                onChange={(e) => update("customBaseUrl", e.target.value)}
                                placeholder="https://openrouter.ai/api/v1"
                                autoComplete="off"
                              />
                            </label>
                            <div className="field-row">
                              <label className="field">
                                <span>Auth header</span>
                                <input
                                  type="text"
                                  value={config.customAuthHeader}
                                  onChange={(e) => update("customAuthHeader", e.target.value)}
                                />
                              </label>
                              <label className="field">
                                <span>Auth prefix</span>
                                <input
                                  type="text"
                                  value={config.customAuthPrefix}
                                  onChange={(e) => update("customAuthPrefix", e.target.value)}
                                />
                              </label>
                            </div>
                            <label className="field">
                              <span>Extra headers JSON</span>
                              <input
                                type="text"
                                value={config.customExtraHeaders}
                                onChange={(e) => update("customExtraHeaders", e.target.value)}
                                placeholder='{"X-Custom-Header": "value"}'
                              />
                            </label>
                          </>
                        )}

                        {config.provider === "gemini" && (
                          <label className="field">
                            <span>Gemini Live real-time audio model</span>
                            <input
                              type="text"
                              value={config.geminiLiveModel}
                              onChange={(e) => update("geminiLiveModel", e.target.value)}
                            />
                          </label>
                        )}

                        {config.provider === "openai" && (
                          <>
                            <label className="field">
                              <span>OpenAI Realtime voice model</span>
                              <input
                                type="text"
                                value={config.openaiRealtimeModel}
                                onChange={(e) => update("openaiRealtimeModel", e.target.value)}
                              />
                            </label>
                            {renderToggleRow(
                              config.useOpenAiResponsesApi,
                              "Use OpenAI Responses API",
                              "Auto-used for gpt-5 / o3 / o4 models",
                              () => update("useOpenAiResponsesApi", !config.useOpenAiResponsesApi),
                            )}
                          </>
                        )}

                        <div className="field-row">
                          <label className="field">
                            <span>Max steps / turn</span>
                            <input
                              type="number"
                              min={1}
                              max={30}
                              value={config.maxStepsPerTurn}
                              onChange={(e) =>
                                update("maxStepsPerTurn", Math.max(1, Number(e.target.value) || 18))
                              }
                            />
                          </label>
                          <label className="field">
                            <span>Live stream FPS</span>
                            <input
                              type="number"
                              min={0.5}
                              max={4}
                              step={0.5}
                              value={config.liveFps}
                              onChange={(e) =>
                                update("liveFps", Math.min(4, Math.max(0.5, Number(e.target.value) || 1)))
                              }
                            />
                          </label>
                        </div>
                      </div>
                    </details>
                  </>
                )}
              </>
            )}

            {tab === "appearance" && (
              <>
                <div className="pane-intro">
                  <h2>Launcher &amp; look</h2>
                  <p>Drag the floating icon anywhere on screen, or click it to expand and shrink.</p>
                </div>

                <div className="launcher-card-grid" role="group" aria-label="Launcher style">
                  {(
                    [
                      { id: "companion", label: "Mini Companion" },
                      { id: "puck", label: "Floating Puck" },
                      { id: "bar", label: "Open Bar" },
                    ] as const
                  ).map((opt) => (
                    <button
                      key={opt.id}
                      type="button"
                      className={`launcher-card ${hudStyle === opt.id ? "is-active" : ""}`}
                      onClick={() => update("hudStyle", opt.id as HudStyle)}
                    >
                      <span className={`launcher-thumb ${opt.id === "bar" ? "is-bar" : ""}`}>
                        {opt.id === "companion" ? (
                          <MiniCompanionFace size={22} mood="idle" />
                        ) : opt.id === "puck" ? (
                          <OverflyMark variant={hudMark} size={20} />
                        ) : (
                          <>
                            <OverflyMark variant={hudMark} size={13} />
                            <span className="launcher-thumb-line" />
                          </>
                        )}
                      </span>
                      <span className="launcher-card-label">{opt.label}</span>
                    </button>
                  ))}
                </div>

                <div className="field">
                  <span>Theme</span>
                  <div className="preset-chips" role="group" aria-label="HUD theme">
                    {(
                      [
                        { id: "raycast", label: "Raycast" },
                        { id: "spotlight", label: "Spotlight" },
                        { id: "fluent", label: "Windows 11" },
                        { id: "nothing", label: "Nothing" },
                      ] as const
                    ).map((opt) => (
                      <button
                        key={opt.id}
                        type="button"
                        className={`preset-chip ${hudTheme === opt.id ? "is-active" : ""}`}
                        onClick={() => update("hudTheme", opt.id as HudTheme)}
                      >
                        {opt.label}
                      </button>
                    ))}
                  </div>
                </div>

                <div className="field-row">
                  <label className="field">
                    <span>Logo mark</span>
                    <select
                      value={hudMark}
                      onChange={(e) => update("hudMark", e.target.value as HudMark)}
                    >
                      <option value="swift-horizon">Swift Horizon</option>
                      <option value="line-swift">Line Swift</option>
                      <option value="horizon-o">Horizon O</option>
                      <option value="orbital-swift">Orbital Swift</option>
                    </select>
                  </label>

                  <div className="field">
                    <span>Default position</span>
                    <div className="preset-chips">
                      {(
                        [
                          { id: "bottom_center", label: "Bottom-center" },
                          { id: "bottom_right", label: "Bottom-right" },
                          { id: "top_center", label: "Top-center" },
                        ] as const
                      ).map((opt) => (
                        <button
                          key={opt.id}
                          type="button"
                          className={`preset-chip ${hudDock === opt.id ? "is-active" : ""}`}
                          onClick={() => update("hudDock", opt.id as HudDock)}
                        >
                          {opt.label}
                        </button>
                      ))}
                    </div>
                  </div>
                </div>
              </>
            )}

            {tab === "voice" && (
              <>
                <div className="pane-intro">
                  <h2>Voice &amp; safety</h2>
                  <p>
                    Press <code>Esc</code> anytime to stop Overfly immediately, or move your mouse to pause.
                  </p>
                </div>

                <div className="switch-stack">
                  {renderToggleRow(
                    config.confirmRiskyActions,
                    "Ask before risky actions",
                    "Confirm deleting files, sending messages, or launching apps",
                    () => update("confirmRiskyActions", !config.confirmRiskyActions),
                  )}
                  {renderToggleRow(
                    config.handsFreeVoice,
                    "Hands-free voice",
                    "Keep listening across commands with automatic voice barge-in",
                    () => update("handsFreeVoice", !config.handsFreeVoice),
                  )}
                  {renderToggleRow(
                    config.speakReplies,
                    "Speak replies aloud",
                    "Read answers using built-in Windows speech",
                    () => update("speakReplies", !config.speakReplies),
                  )}
                  {renderToggleRow(
                    config.allowDeveloperTerminals,
                    "Allow coding terminals",
                    "Let Overfly run PowerShell or coding tools when asked",
                    () => update("allowDeveloperTerminals", !config.allowDeveloperTerminals),
                  )}
                </div>

                <details className="advanced-details">
                  <summary>Speech-to-Text engine ({activeVoiceSummary})</summary>
                  <div className="advanced-grid">
                    <label className="field">
                      <span>Speech backend</span>
                      <select
                        value={config.voiceSttMode}
                        onChange={(e) => update("voiceSttMode", e.target.value as VoiceSttMode)}
                      >
                        <option value="auto">
                          Auto (Gemini Live / Groq / OpenAI / Windows Speech)
                        </option>
                        <option value="groq">Groq Whisper (whisper-large-v3-turbo)</option>
                        <option value="openai">OpenAI Whisper (whisper-1)</option>
                        <option value="custom">Custom / Local Whisper server</option>
                        <option value="webspeech">Windows Offline Speech (free, no key)</option>
                      </select>
                    </label>

                    {(config.voiceSttMode === "custom" ||
                      config.voiceSttMode === "groq" ||
                      config.voiceSttMode === "openai") && (
                      <>
                        {config.voiceSttMode === "custom" && (
                          <label className="field">
                            <span>Whisper Base URL</span>
                            <input
                              type="url"
                              value={config.voiceSttBaseUrl}
                              onChange={(e) => update("voiceSttBaseUrl", e.target.value)}
                              placeholder="http://127.0.0.1:8080/v1"
                            />
                          </label>
                        )}
                        <div className="field-row">
                          <label className="field">
                            <span>STT Model (optional)</span>
                            <input
                              type="text"
                              value={config.voiceSttModel}
                              onChange={(e) => update("voiceSttModel", e.target.value)}
                              placeholder={
                                config.voiceSttMode === "groq"
                                  ? "whisper-large-v3-turbo"
                                  : "whisper-1"
                              }
                            />
                          </label>
                          <label className="field">
                            <span>STT Key override</span>
                            <input
                              type={showKey ? "text" : "password"}
                              value={config.voiceSttApiKey}
                              onChange={(e) => update("voiceSttApiKey", e.target.value)}
                              placeholder="Blank = reuse active key"
                              autoComplete="off"
                            />
                          </label>
                        </div>
                      </>
                    )}
                  </div>
                </details>
              </>
            )}
          </section>
        </div>
      </div>
    </dialog>
  );
}
