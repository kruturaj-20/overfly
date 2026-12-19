import { getCurrentWindow } from "@tauri-apps/api/window";
import { X } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import {
  RepeatClickGuard,
  runAgentTurn,
  runGuardedToolCall,
  type ReviewDecisionResult,
} from "./agent/loop";
import { buildSystemPrompt, getToolsForMode } from "./agent/tools";
import * as overfly from "./bridge/tauriOverfly";
import { ActionTimeline } from "./components/ActionTimeline";
import { ApprovalModal } from "./components/ApprovalModal";
import { BarOverflowMenu, CommandPill } from "./components/CommandPill";
import { FloatingPuck } from "./components/FloatingPuck";
import { LiveViewport } from "./components/LiveViewport";
import { SettingsDrawer } from "./components/SettingsDrawer";
import { GeminiLiveSession } from "./providers/gemini";
import { OpenAiRealtimeSession } from "./providers/openaiRealtime";
import {
  DEFAULT_PROVIDER_CONFIG,
  hasAnyCloudApiKey,
  isActiveProviderConfigured,
  redactSecrets,
  type ProviderConfig,
} from "./types/provider";
import type {
  ActionLogEntry,
  AgentMode,
  CapturedFrame,
  HudLayout,
  OverlayShape,
  PendingConfirmation,
  SafetyState,
  SessionSnapshot,
  UiTreeSnapshot,
  WindowInfo,
} from "./types/overfly";
import { LiveAudioEngine } from "./voice/liveAudio";
import {
  resolveSttBackend,
  setDetectedLocalSttLabel,
  speakReply,
  stopSpeaking,
  UniversalVoiceCapture,
} from "./voice/universalVoice";

const CONFIG_STORAGE_KEY = "overfly_config_v1";
const MODE_STORAGE_KEY = "overfly_mode_v1";
const DOCK_MIGRATION_V2_KEY = "overfly_dock_migrated_bottom_center_v1";

function loadSavedMode(): AgentMode {
  try {
    const saved = localStorage.getItem(MODE_STORAGE_KEY);
    if (saved === "guide" || saved === "act") return saved;
  } catch {
    // ignore
  }
  return "act";
}

function extractSecretMap(cfg: ProviderConfig): Record<string, string> {
  const out: Record<string, string> = {};
  if (cfg.geminiApiKey.trim()) out.geminiApiKey = cfg.geminiApiKey.trim();
  if (cfg.openaiApiKey.trim()) out.openaiApiKey = cfg.openaiApiKey.trim();
  if (cfg.anthropicApiKey.trim()) out.anthropicApiKey = cfg.anthropicApiKey.trim();
  if (cfg.ollamaApiKey.trim()) out.ollamaApiKey = cfg.ollamaApiKey.trim();
  if (cfg.customApiKey.trim()) out.customApiKey = cfg.customApiKey.trim();
  if (cfg.voiceSttApiKey.trim()) out.voiceSttApiKey = cfg.voiceSttApiKey.trim();
  for (const [preset, val] of Object.entries(cfg.customPresetKeys ?? {})) {
    if (val.trim()) out[`preset:${preset}`] = val.trim();
  }
  return out;
}

function stripSecretsForStorage(cfg: ProviderConfig): ProviderConfig {
  return {
    ...cfg,
    geminiApiKey: "",
    openaiApiKey: "",
    anthropicApiKey: "",
    ollamaApiKey: "",
    customApiKey: "",
    voiceSttApiKey: "",
    customPresetKeys: {},
  };
}

function applySecretMap(cfg: ProviderConfig, vault: Record<string, string>): ProviderConfig {
  const presetKeys: Record<string, string> = { ...(cfg.customPresetKeys ?? {}) };
  for (const [k, v] of Object.entries(vault)) {
    if (k.startsWith("preset:") && v) {
      presetKeys[k.slice(7)] = v;
    }
  }
  return {
    ...cfg,
    geminiApiKey: vault.geminiApiKey ?? cfg.geminiApiKey,
    openaiApiKey: vault.openaiApiKey ?? cfg.openaiApiKey,
    anthropicApiKey: vault.anthropicApiKey ?? cfg.anthropicApiKey,
    ollamaApiKey: vault.ollamaApiKey ?? cfg.ollamaApiKey,
    customApiKey: vault.customApiKey ?? cfg.customApiKey,
    voiceSttApiKey: vault.voiceSttApiKey ?? cfg.voiceSttApiKey,
    customPresetKeys: presetKeys,
  };
}

function loadSavedConfig(): ProviderConfig {
  try {
    const raw = localStorage.getItem(CONFIG_STORAGE_KEY);
    if (!raw) return DEFAULT_PROVIDER_CONFIG;
    const merged: ProviderConfig = { ...DEFAULT_PROVIDER_CONFIG, ...JSON.parse(raw) };
    if (!localStorage.getItem(DOCK_MIGRATION_V2_KEY)) {
      merged.hudDock = "bottom_center";
      localStorage.setItem(DOCK_MIGRATION_V2_KEY, "1");
      localStorage.setItem(CONFIG_STORAGE_KEY, JSON.stringify(stripSecretsForStorage(merged)));
    }
    return merged;
  } catch {
    return DEFAULT_PROVIDER_CONFIG;
  }
}

function nowTime(): string {
  return new Date().toLocaleTimeString([], {
    hour12: false,
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

export function App() {
  const [mode, setMode] = useState<AgentMode>(loadSavedMode);
  const [studioOpen, setStudioOpen] = useState<boolean>(() => !overfly.isTauriRuntime());
  const [tickerDismissed, setTickerDismissed] = useState(false);
  const [config, setConfig] = useState<ProviderConfig>(loadSavedConfig);
  const [barExpanded, setBarExpanded] = useState<boolean>(
    () => !overfly.isTauriRuntime() || loadSavedConfig().hudStyle === "bar",
  );
  const [prompt, setPrompt] = useState("");
  const [windows, setWindows] = useState<WindowInfo[]>([]);
  const [selectedHwnd, setSelectedHwnd] = useState<number | null>(null);
  const [frame, setFrame] = useState<CapturedFrame | null>(null);
  const [somDataUrl, setSomDataUrl] = useState<string | null>(null);
  const [somCount, setSomCount] = useState<number>(0);
  const [uiTree, setUiTree] = useState<UiTreeSnapshot | null>(null);
  const [overlayShapes, setOverlayShapes] = useState<OverlayShape[]>([]);
  const [logs, setLogs] = useState<ActionLogEntry[]>([]);
  const [isBusy, setIsBusy] = useState(false);
  const [justCompleted, setJustCompleted] = useState(false);
  const [voiceLive, setVoiceLive] = useState(false);
  const [voiceInterim, setVoiceInterim] = useState(false);
  const [voiceLevel, setVoiceLevel] = useState(0);
  const [, setLocalSttEngineLabel] = useState<string>("");
  const [safety, setSafety] = useState<SafetyState | null>(null);
  const [sessionSnapshot, setSessionSnapshot] = useState<SessionSnapshot | null>(null);
  const [audioProbe, setAudioProbe] = useState<overfly.AudioDeviceProbe | null>(null);
  const [platformInfo, setPlatformInfo] = useState<overfly.PlatformInfo | null>(null);
  const [cdpStatus, setCdpStatus] = useState<overfly.CdpStatus | null>(null);
  const [codingClis, setCodingClis] = useState<overfly.CodingCliInfo[]>([]);
  const [stepStatus, setStepStatus] = useState<string | null>(null);
  const [indexedAppsCount, setIndexedAppsCount] = useState<number>(0);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [vaultHydrated, setVaultHydrated] = useState<boolean>(() => !overfly.isTauriRuntime());
  const [ollamaReachable, setOllamaReachable] = useState<boolean>(false);
  const [setupPromptDismissed, setSetupPromptDismissed] = useState<boolean>(false);
  const [menuOpen, setMenuOpen] = useState(false);
  const [menuOpensUp, setMenuOpensUp] = useState<boolean>(() => {
    const d = loadSavedConfig().hudDock ?? "bottom_center";
    return d === "bottom_right" || d === "bottom_center";
  });
  const [pendingConfirm, setPendingConfirm] = useState<PendingConfirmation | null>(null);
  const menuTransitionRef = useRef(false);

  const abortedRef = useRef(false);
  const confirmResolverRef = useRef<((res: ReviewDecisionResult) => void) | null>(null);
  const liveSessionRef = useRef<GeminiLiveSession | null>(null);
  const openaiRealtimeRef = useRef<OpenAiRealtimeSession | null>(null);
  const audioRef = useRef<LiveAudioEngine | null>(null);
  const universalVoiceRef = useRef<UniversalVoiceCapture | null>(null);
  const frameTimerRef = useRef<number | null>(null);
  const latestFrameRef = useRef<CapturedFrame | null>(null);
  const latestUiTreeRef = useRef<UiTreeSnapshot | null>(null);
  const liveGenerationRef = useRef<number | null>(null);
  const modeRef = useRef<AgentMode>(mode);
  const configRef = useRef<ProviderConfig>(config);
  const lastLayoutKeyRef = useRef<string | null>(null);
  const prevBusyRef = useRef(false);
  const promptInputRef = useRef<HTMLInputElement | null>(null);
  const toggleVoiceRef = useRef<() => void>(() => {});

  useEffect(() => {
    const wasBusy = prevBusyRef.current;
    prevBusyRef.current = isBusy;
    if (wasBusy && !isBusy && !abortedRef.current && logs[0]?.kind !== "error") {
      setJustCompleted(true);
      const timer = window.setTimeout(() => setJustCompleted(false), 1800);
      return () => window.clearTimeout(timer);
    }
    if (isBusy) {
      setJustCompleted(false);
    }
  }, [isBusy, logs]);

  useEffect(() => {
    modeRef.current = mode;
    try {
      localStorage.setItem(MODE_STORAGE_KEY, mode);
    } catch {
      // ignore
    }
  }, [mode]);

  useEffect(() => {
    configRef.current = config;
    if (overfly.isTauriRuntime()) {
      void overfly.setAllowTerminals(Boolean(config.allowDeveloperTerminals)).catch(() => {});
    }
  }, [config]);

  const updateFrame = useCallback((next: CapturedFrame) => {
    latestFrameRef.current = next;
    setFrame(next);
  }, []);

  const updateUiTree = useCallback((next: UiTreeSnapshot) => {
    latestUiTreeRef.current = next;
    setUiTree(next);
  }, []);

  const pushLog = useCallback((entry: Omit<ActionLogEntry, "id" | "timestamp">) => {
    const safeEntry: Omit<ActionLogEntry, "id" | "timestamp"> = {
      ...entry,
      title: redactSecrets(entry.title),
      detail: entry.detail ? redactSecrets(entry.detail) : entry.detail,
    };
    setTickerDismissed(false);
    setLogs((prev) => [
      {
        ...safeEntry,
        id: `${Date.now()}_${Math.random().toString(36).slice(2, 7)}`,
        timestamp: nowTime(),
      },
      ...prev.slice(0, 149),
    ]);
    if (
      safeEntry.kind === "assistant" &&
      safeEntry.title === "Response" &&
      safeEntry.detail &&
      configRef.current.speakReplies
    ) {
      speakReply(safeEntry.detail);
    }
  }, []);

  const probeLocalOllama = useCallback(async (baseUrl: string) => {
    const cleanBase = (baseUrl.trim() || "http://127.0.0.1:11434").replace(/\/+$/, "");
    try {
      const res = await overfly.proxyProviderHttp({
        url: `${cleanBase}/api/tags`,
        method: "GET",
        headers: {},
      });
      setOllamaReachable(res.status >= 200 && res.status < 300);
    } catch {
      setOllamaReachable(false);
    }
  }, []);

  const hudStyle = config.hudStyle ?? "companion";
  const hudTheme = config.hudTheme ?? "raycast";
  const hudMark = config.hudMark ?? "swift-horizon";
  const hudDock = config.hudDock ?? "bottom_center";

  const latestLog = logs[0] ?? null;
  const isStopped = Boolean(safety?.emergency_stopped || safety?.human_paused);
  const needsAiSetup =
    vaultHydrated &&
    !hasAnyCloudApiKey(config) &&
    !isActiveProviderConfigured(config, ollamaReachable);
  // Any launcher style can shrink to the compact floating icon with 1 click on the bar icon;
  // `hudStyle === "bar"` simply starts expanded by default on launch.
  const showPuckMode = !studioOpen && !barExpanded && !settingsOpen && !pendingConfirm;
  const puckIsActive = isBusy || voiceLive || isStopped;
  const showMenuOverlay = !studioOpen && !showPuckMode && !settingsOpen && !pendingConfirm && menuOpen;
  const showFirstRunSetup =
    needsAiSetup &&
    !setupPromptDismissed &&
    !latestLog &&
    !isBusy &&
    !voiceLive &&
    !isStopped;
  const showPillTicker =
    !studioOpen &&
    !showPuckMode &&
    !showMenuOverlay &&
    !isBusy &&
    (showFirstRunSetup ||
      (!tickerDismissed &&
        (overlayShapes.length > 0 ||
          latestLog?.kind === "assistant" ||
          latestLog?.kind === "error" ||
          latestLog?.kind === "safety")));

  const handleCloseMenu = useCallback(() => {
    setMenuOpen(false);
  }, []);

  useEffect(() => {
    if (!overfly.isTauriRuntime()) return;
    const desired: HudLayout = studioOpen
      ? "studio"
      : settingsOpen || Boolean(pendingConfirm)
        ? "pill_dialog"
        : showPuckMode
          ? puckIsActive
            ? "puck_active"
            : "puck"
          : showMenuOverlay
            ? "pill_menu"
            : showPillTicker
              ? "pill_ticker"
              : "pill";
    const key = `${desired}@${hudDock}`;
    if (lastLayoutKeyRef.current === key) return;
    // When shrinking from pill_menu -> pill/pill_ticker, wait 1 rAF so the popover unmounts cleanly first
    if (
      lastLayoutKeyRef.current?.startsWith("pill_menu@") &&
      (desired === "pill" || desired === "pill_ticker")
    ) {
      let cancelled = false;
      const raf = window.requestAnimationFrame(() => {
        if (cancelled) return;
        lastLayoutKeyRef.current = key;
        void overfly
          .setHudLayout(desired, hudDock)
          .then((opensUp) => setMenuOpensUp(opensUp))
          .catch(() => {});
      });
      return () => {
        cancelled = true;
        window.cancelAnimationFrame(raf);
      };
    }
    lastLayoutKeyRef.current = key;
    void overfly
      .setHudLayout(desired, hudDock)
      .then((opensUp) => setMenuOpensUp(opensUp))
      .catch(() => {});
  }, [
    studioOpen,
    settingsOpen,
    pendingConfirm,
    showPuckMode,
    puckIsActive,
    showMenuOverlay,
    showPillTicker,
    hudDock,
  ]);

  // Global in-app shortcuts: Ctrl+, opens Settings, Ctrl+I toggles Inspector, Esc closes menu
  useEffect(() => {
    const onKeyDown = (e: globalThis.KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key === ",") {
        e.preventDefault();
        setMenuOpen(false);
        setSettingsOpen(true);
      } else if ((e.ctrlKey || e.metaKey) && (e.key === "i" || e.key === "I")) {
        e.preventDefault();
        setMenuOpen(false);
        setBarExpanded(true);
        setStudioOpen((v) => !v);
      } else if (e.key === "Escape" && menuOpen) {
        e.preventDefault();
        setMenuOpen(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [menuOpen]);

  const refreshWindows = useCallback(async () => {
    if (!overfly.isTauriRuntime()) return;
    try {
      const [list, st, snap, audio, apps, plat, cdp, clis] = await Promise.all([
        overfly.listWindows(),
        overfly.getSafetyState(),
        overfly.getSessionSnapshot().catch(() => null),
        overfly.voiceProbeDevices().catch(() => null),
        overfly.listInstalledApps().catch(() => []),
        overfly.getPlatformInfo().catch(() => null),
        overfly.cdpProbe().catch(() => null),
        overfly.terminalProbeClis().catch(() => []),
      ]);
      setWindows(list);
      setSafety(st);
      if (snap) setSessionSnapshot(snap);
      if (audio) setAudioProbe(audio);
      if (plat) setPlatformInfo(plat);
      if (cdp) setCdpStatus(cdp);
      setCodingClis(clis);
      setIndexedAppsCount(apps.length);
    } catch (e) {
      pushLog({ kind: "error", title: "Window enumeration failed", detail: String(e) });
    }
  }, [pushLog]);

  const stopAllVoice = useCallback(() => {
    if (frameTimerRef.current !== null) {
      window.clearInterval(frameTimerRef.current);
      frameTimerRef.current = null;
    }
    audioRef.current?.dispose();
    audioRef.current = null;
    liveSessionRef.current?.close();
    liveSessionRef.current = null;
    openaiRealtimeRef.current?.close();
    openaiRealtimeRef.current = null;
    universalVoiceRef.current?.cancel();
    universalVoiceRef.current = null;
    stopSpeaking();
    setVoiceLive(false);
    setVoiceInterim(false);
    setVoiceLevel(0);
    setStepStatus(null);
    const liveGen = liveGenerationRef.current;
    liveGenerationRef.current = null;
    if (overfly.isTauriRuntime()) {
      void overfly.setTurnActive(false);
      if (liveGen !== null) {
        void overfly.endSessionTurn(liveGen);
      }
      void overfly.clearOverlay().catch(() => {});
    }
  }, []);

  useEffect(() => {
    void refreshWindows();
    if (overfly.isTauriRuntime()) {
      // Pre-warm local faster-whisper daemon in background so first voice prompt has 0ms model load latency
      void overfly
        .voiceWarmupLocalStt()
        .then((label) => {
          setDetectedLocalSttLabel(label);
          setLocalSttEngineLabel(label);
        })
        .catch(() => {});
    }
    let unsub = () => {};
    void overfly
      .subscribeSafetyEvents({
        onEmergencyStop: (msg) => {
          abortedRef.current = true;
          stopAllVoice();
          setIsBusy(false);
          setOverlayShapes([]);
          pushLog({ kind: "safety", title: "Emergency stop (Esc)", detail: msg });
          void overfly.getSafetyState().then(setSafety);
        },
        onHumanTakeover: (msg) => {
          abortedRef.current = true;
          setIsBusy(false);
          pushLog({ kind: "safety", title: "Paused — human takeover", detail: msg });
          void overfly.getSafetyState().then(setSafety);
        },
        onSessionState: (snap) => {
          setSessionSnapshot(snap);
          setSafety((prev) => ({
            emergency_stopped: snap.emergency_stopped,
            human_paused: snap.human_paused,
            turn_active: snap.state === "acting",
            desktop_locked: snap.desktop_locked,
            hooks_installed: snap.hooks_installed,
            self_pid: prev?.self_pid ?? 0,
          }));
          if (snap.state === "stopped" || snap.state === "paused") {
            abortedRef.current = true;
          }
        },
        onHotkeySummon: () => {
          setBarExpanded(true);
          window.setTimeout(() => {
            promptInputRef.current?.focus();
            promptInputRef.current?.select();
          }, 50);
        },
        onHotkeyVoice: () => {
          toggleVoiceRef.current();
        },
        onTrayOpenSettings: () => {
          setMenuOpen(false);
          setBarExpanded(true);
          setSettingsOpen(true);
        },
        onTrayTogglePill: () => {
          setBarExpanded(true);
          window.setTimeout(() => {
            promptInputRef.current?.focus();
          }, 50);
        },
      })
      .then((fn) => {
        unsub = fn;
      });
    return () => {
      unsub();
      stopAllVoice();
    };
  }, [pushLog, refreshWindows, stopAllVoice]);

  // Hydrate API keys from OS-encrypted Windows DPAPI vault (and migrate/scrub any legacy plaintext
  // localStorage keys) + apply optional declarative ~/.overfly/overfly.toml defaults on startup.
  useEffect(() => {
    if (!overfly.isTauriRuntime()) {
      setVaultHydrated(true);
      if (!hasAnyCloudApiKey(configRef.current)) {
        void probeLocalOllama(configRef.current.ollamaBaseUrl);
      }
      return;
    }
    let cancelled = false;
    void (async () => {
      let hydratedCfg = configRef.current;
      try {
        const [vault, tomlCfg] = await Promise.all([
          overfly.secretsLoad().catch(() => ({} as Record<string, string>)),
          overfly.loadOverflyConfig().catch(() => null),
        ]);
        if (cancelled) return;

        setConfig((prev) => {
          const legacySecrets = extractSecretMap(prev);
          const mergedVault = { ...legacySecrets, ...vault };
          let next = applySecretMap(prev, mergedVault);

          // If legacy plaintext keys were present in localStorage, migrate into DPAPI & scrub!
          if (Object.keys(legacySecrets).length > 0) {
            void overfly.secretsSave(mergedVault).catch(() => {});
            try {
              localStorage.setItem(CONFIG_STORAGE_KEY, JSON.stringify(stripSecretsForStorage(next)));
            } catch {
              // ignore
            }
          }

          // Apply declarative overfly.toml defaults when present
          if (tomlCfg?.source_path) {
            const b = tomlCfg.brain;
            const s = tomlCfg.speech;
            const m = tomlCfg.motor;
            if (b.provider && ["gemini", "openai", "anthropic", "ollama", "custom"].includes(b.provider)) {
              next = { ...next, provider: b.provider as ProviderConfig["provider"] };
            }
            if (b.model) {
              if (next.provider === "gemini") next.geminiModel = b.model;
              else if (next.provider === "openai") next.openaiModel = b.model;
              else if (next.provider === "anthropic") next.anthropicModel = b.model;
              else if (next.provider === "ollama") next.ollamaModel = b.model;
              else next.customModel = b.model;
            }
            if (b.base_url) {
              if (next.provider === "ollama") next.ollamaBaseUrl = b.base_url;
              else next.customBaseUrl = b.base_url;
            }
            if (b.custom_preset) next.customPreset = b.custom_preset;
            if (typeof b.responses_api === "boolean") next.useOpenAiResponsesApi = b.responses_api;
            if (typeof b.max_steps === "number" && b.max_steps >= 1) next.maxStepsPerTurn = b.max_steps;
            if (s.mode && ["auto", "groq", "openai", "custom", "webspeech"].includes(s.mode)) {
              next.voiceSttMode = s.mode as ProviderConfig["voiceSttMode"];
            }
            if (s.model) next.voiceSttModel = s.model;
            if (s.base_url) next.voiceSttBaseUrl = s.base_url;
            if (typeof s.hands_free === "boolean") next.handsFreeVoice = s.hands_free;
            if (typeof s.speak_replies === "boolean") next.speakReplies = s.speak_replies;
            if (typeof m.confirm_risky_actions === "boolean") next.confirmRiskyActions = m.confirm_risky_actions;
            if (typeof m.allow_developer_terminals === "boolean") {
              next.allowDeveloperTerminals = m.allow_developer_terminals;
            }
            if (typeof m.live_fps === "number" && m.live_fps > 0) next.liveFps = m.live_fps;
          }
          hydratedCfg = next;
          return next;
        });
      } catch {
        // Non-fatal startup vault load
      } finally {
        if (!cancelled) {
          setVaultHydrated(true);
          if (!hasAnyCloudApiKey(hydratedCfg)) {
            void probeLocalOllama(hydratedCfg.ollamaBaseUrl);
          }
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [probeLocalOllama]);

  const handleConfigChange = (next: ProviderConfig) => {
    setConfig(next);
    if (overfly.isTauriRuntime()) {
      // Store ALL API keys encrypted in Windows DPAPI vault, NEVER in plaintext localStorage!
      void overfly.secretsSave(extractSecretMap(next)).catch(() => {});
    }
    // Always strip secrets before touching localStorage in EVERY runtime mode
    try {
      localStorage.setItem(CONFIG_STORAGE_KEY, JSON.stringify(stripSecretsForStorage(next)));
    } catch {
      // Ignore storage quota errors
    }
  };

  const requestConfirmation = useCallback(
    async (req: PendingConfirmation): Promise<ReviewDecisionResult> => {
      // On Windows Tauri runtime, use the non-activating DPI-scaled native Win32 inline Review Bar
      // (zero focus steal, zero 640px modal bloat, synthetic-click immune, full-RGBA drift recheck!).
      if (overfly.isTauriRuntime()) {
        const res = await overfly.requestNativeReview({
          summary: req.summary,
          reason: req.reason,
          argsPreview: req.argsPreview,
          timeoutSecs: 12,
        });
        return {
          approved: res.approved,
          outcome: res.outcome,
          reason: res.reason,
        };
      }
      // Browser-preview fallback modal
      return new Promise((resolve) => {
        confirmResolverRef.current = resolve;
        setPendingConfirm(req);
      });
    },
    [],
  );

  const handleConfirmDecision = (approved: boolean) => {
    setPendingConfirm(null);
    const resolver = confirmResolverRef.current;
    confirmResolverRef.current = null;
    resolver?.({
      approved,
      outcome: approved ? "approved" : "cancelled",
    });
  };

  const handleCaptureNow = async () => {
    if (!overfly.isTauriRuntime()) {
      pushLog({
        kind: "error",
        title: "Browser preview mode",
        detail: "Launch via `pnpm tauri:dev` to access native Windows screen capture & UIA.",
      });
      return;
    }
    try {
      const obs = await overfly.observeTarget({
        hwnd: selectedHwnd,
        annotateSom: true,
      });
      updateFrame(obs.frame);
      setSomDataUrl(obs.som_data_url ?? null);
      setSomCount(obs.som_count);
      if (obs.ui_tree) {
        updateUiTree(obs.ui_tree);
      }
      void overfly.getSessionSnapshot().then(setSessionSnapshot).catch(() => {});
      pushLog({
        kind: "tool",
        title: selectedHwnd
          ? `Observed window (${obs.som_count} SoM tags)`
          : `Observed desktop (${obs.som_count} SoM tags)`,
        detail: `${obs.frame.capture_method} · ${obs.frame.width}×${obs.frame.height}${
          obs.active_window ? ` · Target: ${obs.active_window.exe_name}` : ""
        }`,
        latencyMs: obs.frame.capture_ms,
      });
    } catch (e) {
      pushLog({ kind: "error", title: "Observation failed", detail: String(e) });
    }
  };

  const handleLaunchCdpBrowser = async () => {
    if (!overfly.isTauriRuntime()) return;
    try {
      const msg = await overfly.cdpLaunchBrowser("chrome", "https://www.google.com");
      pushLog({ kind: "tool", title: "Chrome CDP launched", detail: msg });
      window.setTimeout(() => {
        void overfly.cdpProbe().then(setCdpStatus).catch(() => {});
        void refreshWindows();
      }, 1300);
    } catch (e) {
      pushLog({ kind: "error", title: "Chrome CDP launch failed", detail: String(e) });
    }
  };

  const handleTestReviewBar = async () => {
    if (!overfly.isTauriRuntime()) return;
    pushLog({
      kind: "safety",
      title: "Opened native Win32 inline Review Bar",
      detail: "Click Confirm, Cancel, or Stop on the floating amber bar (12s timeout)",
    });
    try {
      const res = await overfly.requestNativeReview({
        summary: "Demo risky action (no side effect)",
        reason: "Phase B Native Review Bar · zero focus steal · synthetic-click immune · drift check",
        argsPreview: "preview_only=true",
        timeoutSecs: 12,
      });
      pushLog({
        kind: res.approved ? "tool" : "safety",
        title: `Review Bar outcome: ${res.outcome}`,
        detail: res.reason ?? (res.approved ? "Approved by real human click" : "Action blocked"),
      });
    } catch (e) {
      pushLog({ kind: "error", title: "Review Bar failed", detail: String(e) });
    }
  };

  const handleInspectTree = async () => {
    if (!selectedHwnd || !overfly.isTauriRuntime()) return;
    try {
      const snap = await overfly.getUiTree(selectedHwnd, 160, false);
      updateUiTree(snap);
      pushLog({
        kind: "tool",
        title: `UIA tree: ${snap.elements.length} elements`,
        detail: snap.diff_summary ?? snap.focused_element ?? undefined,
        latencyMs: snap.capture_ms,
      });
    } catch (e) {
      pushLog({ kind: "error", title: "UIA inspection failed", detail: String(e) });
    }
  };

  const handleTestOverlay = async () => {
    if (!overfly.isTauriRuntime()) return;
    const win = windows.find((w) => w.hwnd === selectedHwnd);
    const accent = mode === "guide" ? "#38BDF8" : "#F59E0B";
    const ox = win ? win.rect.x + 28 : 140;
    const oy = win ? win.rect.y + 56 : 140;
    const shapes: OverlayShape[] = [
      {
        type: "box",
        x: ox,
        y: oy,
        width: 260,
        height: 58,
        label: "1. Rounded Vector Box",
        color: accent,
      },
      {
        type: "circle",
        x: ox + 320,
        y: oy + 29,
        radius: 26,
        label: "2. Focus Ring",
        color: accent,
      },
      {
        type: "arrow",
        from_x: ox + 266,
        from_y: oy + 29,
        to_x: ox + 292,
        to_y: oy + 29,
        color: accent,
      },
    ];
    try {
      await overfly.setOverlayShapes(
        shapes,
        "OVERFLY VECTOR OVERLAY — CLICK-THROUGH & CAPTURE-EXCLUDED",
        mode,
      );
      setOverlayShapes(shapes);
      pushLog({
        kind: "overlay",
        title: "Rendered anti-aliased vector overlay",
        detail: `Box + Circle + Arrow at (${ox}, ${oy}) — excluded from screenshots`,
      });
    } catch (e) {
      pushLog({ kind: "error", title: "Overlay failed", detail: String(e) });
    }
  };

  const handleClearOverlay = async () => {
    setOverlayShapes([]);
    if (overfly.isTauriRuntime()) {
      await overfly.clearOverlay();
    }
  };

  const handleResetSafety = async () => {
    if (!overfly.isTauriRuntime()) return;
    const st = await overfly.resetSafetyStop();
    setSafety(st);
    pushLog({ kind: "safety", title: "Safety state reset — ready" });
  };

  const handleCloseApp = () => {
    if (overfly.isTauriRuntime()) {
      void getCurrentWindow().close();
    }
  };

  const executePrompt = useCallback(
    async (taskText: string) => {
      const task = taskText.trim();
      if (!task || isBusy) return;
      stopSpeaking();
      abortedRef.current = false;
      setIsBusy(true);
      setTickerDismissed(false);
      setPrompt("");
      const activeMode = modeRef.current;
      const activeCfg = configRef.current;
      pushLog({ kind: "user", title: task, mode: activeMode });

      const selectedWin = windows.find((w) => w.hwnd === selectedHwnd) ?? null;

      try {
        if (overfly.isTauriRuntime()) {
          const st = await overfly.resetSafetyStop();
          setSafety(st);
        }
        await runAgentTurn({
          prompt: task,
          mode: activeMode,
          config: activeCfg,
          selectedWindow: selectedWin,
          needsAiSetup:
            !hasAnyCloudApiKey(activeCfg) &&
            !isActiveProviderConfigured(activeCfg, ollamaReachable),
          onRequireSetup: () => {
            setPrompt(task);
            setSettingsOpen(true);
            pushLog({
              kind: "safety",
              title: "Connect your AI first",
              detail:
                "Connect free local Ollama or paste any API key — Gemini, OpenAI, Claude, OpenRouter, Groq.",
            });
          },
          callbacks: {
            onLog: pushLog,
            onFrame: updateFrame,
            onSomPreview: (url, count) => {
              setSomDataUrl(url);
              setSomCount(count);
            },
            onUiTree: updateUiTree,
            onOverlayPreview: setOverlayShapes,
            onStepStatus: setStepStatus,
            requestConfirmation,
            isAborted: () => abortedRef.current,
          },
        });
      } catch (e) {
        pushLog({
          kind: "error",
          title: "Turn failed",
          detail: e instanceof Error ? e.message : String(e),
        });
      } finally {
        setIsBusy(false);
        if (overfly.isTauriRuntime()) {
          void overfly.getSafetyState().then(setSafety);
        }
      }
    },
    [isBusy, ollamaReachable, pushLog, requestConfirmation, selectedHwnd, updateFrame, windows],
  );

  const handleSubmit = () => {
    void executePrompt(prompt);
  };

  const handleStop = () => {
    abortedRef.current = true;
    stopAllVoice();
    setIsBusy(false);
    setOverlayShapes([]);
    if (overfly.isTauriRuntime()) {
      void overfly.interruptSession("Stop requested by user");
    }
    pushLog({ kind: "safety", title: "Stop requested by user" });
  };

  const useGeminiLiveVoice =
    config.provider === "gemini" &&
    config.voiceSttMode === "auto" &&
    Boolean(config.geminiApiKey.trim());

  const useOpenAiRealtimeVoice =
    config.provider === "openai" &&
    config.voiceSttMode === "auto" &&
    Boolean(config.openaiApiKey.trim());

  const voiceBackendLabel = useGeminiLiveVoice
    ? "Gemini Live"
    : useOpenAiRealtimeVoice
      ? "OpenAI Realtime"
      : `${resolveSttBackend(config).label}${config.handsFreeVoice ? " (Hands-Free)" : ""}`;

  const startUniversalVoiceCapture = async (fallbackNotice?: string) => {
    const capture = new UniversalVoiceCapture();
    universalVoiceRef.current = capture;
    setBarExpanded(true);
    setVoiceLive(true);
    setVoiceInterim(false);
    setPrompt("");
    let sawError = false;
    try {
      await capture.start(
        configRef.current,
        {
          onLevel: setVoiceLevel,
          onStatus: (status) => {
            setStepStatus(status);
            if (!sawError) {
              const isCancelHint =
                /no speech|too short|heard silence|cancelled/i.test(status);
              pushLog({
                kind: isCancelHint ? "safety" : "tool",
                title: status,
                mode: modeRef.current,
              });
            }
          },
          onInterimTranscript: (partial) => {
            setVoiceInterim(true);
            setPrompt(partial);
          },
          onBargeIn: () => {
            stopSpeaking();
          },
          onDeviceSwitched: (role) => {
            pushLog({
              kind: "tool",
              title: `Audio hotplug: switched ${role}`,
              mode: modeRef.current,
            });
          },
          onTranscript: (text, latencyMs, backendLabel, meta) => {
            setVoiceInterim(false);
            setStepStatus(null);
            setPrompt(text);
            if (meta?.lowConfidence) {
              const pct = Math.round((meta.confidence ?? 0) * 100);
              setBarExpanded(true);
              pushLog({
                kind: "safety",
                title: `Check voice transcript (${pct}% confidence)`,
                detail: `Heard "${text}" — press Enter to run, edit it, or add a free Groq key in Settings → Voice for Whisper accuracy.`,
                latencyMs,
                mode: modeRef.current,
              });
              window.setTimeout(() => {
                promptInputRef.current?.focus();
                promptInputRef.current?.select();
              }, 60);
              return;
            }
            pushLog({
              kind: "tool",
              title: `Heard (${backendLabel})`,
              detail: text,
              latencyMs,
              mode: modeRef.current,
            });
            setStepStatus(`Running: ${text}`);
            void executePrompt(text);
          },
          onError: (message) => {
            sawError = true;
            setVoiceInterim(false);
            setStepStatus(null);
            pushLog({ kind: "error", title: "Voice error", detail: message });
          },
          onDone: () => {
            universalVoiceRef.current = null;
            setVoiceLive(false);
            setVoiceInterim(false);
            setVoiceLevel(0);
            setStepStatus(null);
          },
        },
        { continuous: configRef.current.handsFreeVoice },
      );
      if (fallbackNotice) {
        setStepStatus(fallbackNotice);
      }
    } catch (e) {
      universalVoiceRef.current = null;
      setVoiceLive(false);
      setVoiceInterim(false);
      setVoiceLevel(0);
      setStepStatus(null);
      pushLog({
        kind: "error",
        title: "Microphone access failed",
        detail: e instanceof Error ? e.message : String(e),
      });
    }
  };

  const handleToggleVoice = async () => {
    // If Universal Voice capture is currently listening:
    // - in hands-free continuous mode, clicking Mic stops the hands-free loop cleanly;
    // - in single-shot mode, clicking Mic finishes & transcribes immediately.
    if (universalVoiceRef.current) {
      if (universalVoiceRef.current.isContinuous()) {
        stopAllVoice();
        pushLog({ kind: "safety", title: "Stopped hands-free continuous voice" });
      } else {
        await universalVoiceRef.current.stopAndTranscribe();
      }
      return;
    }
    // If Gemini Live or OpenAI Realtime is running, stop it
    if (voiceLive) {
      stopAllVoice();
      pushLog({ kind: "safety", title: "Stopped live voice & screen stream" });
      return;
    }

    // Auto-expand command bar when starting voice so live dictated text is visible immediately
    setBarExpanded(true);
    setPrompt("");
    setVoiceInterim(false);

    // Path A1: Gemini Live real-time bidirectional audio + screen WebSocket
    if (useGeminiLiveVoice) {
      const selectedWin = windows.find((w) => w.hwnd === selectedHwnd) ?? null;
      const session = new GeminiLiveSession();
      const audio = new LiveAudioEngine();
      const liveRepeatGuard = new RepeatClickGuard();
      const cancelledToolIds = new Set<string>();
      const liveTurnShapes: OverlayShape[] = [];
      let liveActiveWindow: WindowInfo | null = selectedWin;
      let lastLivePromptHint = "";
      let liveInputBuf = "";
      let fellBackToUniversal = false;

      abortedRef.current = false;
      liveSessionRef.current = session;
      audioRef.current = audio;

      const fallbackFromGeminiLive = (reasonText: string) => {
        if (fellBackToUniversal) return;
        fellBackToUniversal = true;
        stopAllVoice();
        const fallbackLabel = resolveSttBackend(configRef.current).label;
        pushLog({
          kind: "safety",
          title: `Switched to ${fallbackLabel}`,
          detail: `Gemini Live unavailable (${reasonText}) — listening with WASAPI mic instead.`,
        });
        void startUniversalVoiceCapture(`Listening (${fallbackLabel}) — speak now...`);
      };

      if (overfly.isTauriRuntime()) {
        const snap = await overfly.beginSessionTurn(mode);
        liveGenerationRef.current = snap.generation_id;
        setSessionSnapshot(snap);
      }

      session.connect({
        config,
        systemPrompt: buildSystemPrompt(
          mode,
          selectedWin ? `${selectedWin.exe_name} — ${selectedWin.title}` : "Primary desktop",
          0,
          {
            cdpConnected: Boolean(cdpStatus?.connected),
            allowTerminals: config.allowDeveloperTerminals,
          },
        ),
        tools: getToolsForMode(mode, {
          cdpConnected: Boolean(cdpStatus?.connected),
          allowTerminals: config.allowDeveloperTerminals,
        }),
        onAudioPcm24k: (pcm) => audio.playPcm24k(pcm),
        onInputTranscript: (txt) => {
          liveInputBuf = liveInputBuf ? `${liveInputBuf}${txt}` : txt;
          const display = liveInputBuf.trim();
          lastLivePromptHint = display;
          setVoiceInterim(true);
          setPrompt(display);
          pushLog({
            kind: "user",
            title: "Heard (Gemini Live)",
            detail: display,
            mode: modeRef.current,
          });
        },
        onText: (txt) => {
          liveInputBuf = "";
          setVoiceInterim(false);
          pushLog({ kind: "assistant", title: "Live voice", detail: txt, mode: modeRef.current });
        },
        onToolCallCancellation: (ids) => {
          for (const id of ids) cancelledToolIds.add(id);
          pushLog({
            kind: "safety",
            title: "Live tool call cancelled",
            detail: `Cancelled ${ids.length} pending live action(s)`,
            mode: modeRef.current,
          });
        },
        onInterrupted: () => {
          void overfly.voiceAllowsActivity().then((allowed) => {
            if (!allowed) return;
            audio.interruptPlayback();
            pushLog({ kind: "safety", title: "Voice barge-in — interrupted response" });
          });
        },
        onStatus: (status) => {
          setStepStatus(status);
          pushLog({ kind: "tool", title: status, mode: modeRef.current });
        },
        onError: (err) => {
          if (!session.isReady()) {
            fallbackFromGeminiLive(err);
            return;
          }
          pushLog({ kind: "error", title: "Live voice error", detail: err });
          stopAllVoice();
        },
        onClose: ({ code, reason, wasReady }) => {
          if (!wasReady) {
            fallbackFromGeminiLive(reason || `WebSocket closed (${code})`);
            return;
          }
          stopAllVoice();
          if (code !== 1000) {
            pushLog({
              kind: "error",
              title: "Live voice disconnected",
              detail: reason || `WebSocket closed with code ${code}`,
            });
          } else {
            pushLog({ kind: "safety", title: "Live voice session ended" });
          }
        },
        onToolCalls: async (calls) => {
          const responses: Array<{ id: string; name: string; output: string }> = [];
          const activeMode = modeRef.current;
          const activeCfg = configRef.current;
          for (const call of calls) {
            if (cancelledToolIds.delete(call.id)) {
              responses.push({
                id: call.id,
                name: call.name,
                output: "Cancelled by user barge-in.",
              });
              continue;
            }
            const guarded = await runGuardedToolCall({
              call,
              mode: activeMode,
              promptHint: lastLivePromptHint,
              confirmRiskyActions: activeCfg.confirmRiskyActions,
              selectedWindow: selectedWin,
              activeWindow: liveActiveWindow,
              lastFrame: latestFrameRef.current,
              lastUiTree: latestUiTreeRef.current,
              repeatGuard: liveRepeatGuard,
              turnShapes: liveTurnShapes,
              generationId: liveGenerationRef.current,
              stepPrefix: "Live · ",
              logTitlePrefix: "Live: ",
              callbacks: {
                onLog: pushLog,
                onFrame: updateFrame,
                onSomPreview: (url, count) => {
                  setSomDataUrl(url);
                  setSomCount(count);
                },
                onUiTree: updateUiTree,
                onOverlayPreview: setOverlayShapes,
                onStepStatus: setStepStatus,
                requestConfirmation,
                isAborted: () => abortedRef.current,
              },
            });
            liveActiveWindow = guarded.activeWindow;
            responses.push({ id: call.id, name: call.name, output: guarded.output });
            if (guarded.status === "stopped") {
              abortedRef.current = true;
              session.sendToolResponse(responses);
              stopAllVoice();
              return;
            }
          }
          setStepStatus(null);
          session.sendToolResponse(responses);
        },
      });

      try {
        await audio.startMic({
          onPcm16kChunk: (chunk) => session.sendAudioChunk(chunk),
          onLevel: setVoiceLevel,
          onDeviceSwitched: (role) =>
            pushLog({ kind: "tool", title: `Audio hotplug: switched ${role}`, mode: modeRef.current }),
        });
        if (fellBackToUniversal) return;
        setVoiceLive(true);

        const intervalMs = Math.max(250, Math.round(1000 / config.liveFps));
        let frameCaptureInFlight = false;
        frameTimerRef.current = window.setInterval(async () => {
          if (frameCaptureInFlight || !overfly.isTauriRuntime() || !session.isReady()) return;
          frameCaptureInFlight = true;
          try {
            const captured = selectedHwnd
              ? await overfly.captureWindow(selectedHwnd, 960, 68)
              : await overfly.captureDesktop(960, 68);
            if (captured.changed && session.isReady()) {
              updateFrame(captured);
              session.sendVideoFrame(captured.data_url);
            }
          } catch {
            // Skip transient frame failures
          } finally {
            frameCaptureInFlight = false;
          }
        }, intervalMs);
      } catch (e) {
        pushLog({
          kind: "error",
          title: "Microphone access denied",
          detail: e instanceof Error ? e.message : String(e),
        });
        stopAllVoice();
      }
      return;
    }

    // Path A2: OpenAI Realtime full-duplex audio + unified guarded tool execution
    if (useOpenAiRealtimeVoice) {
      const selectedWin = windows.find((w) => w.hwnd === selectedHwnd) ?? null;
      const session = new OpenAiRealtimeSession();
      const audio = new LiveAudioEngine();
      const liveRepeatGuard = new RepeatClickGuard();
      const liveTurnShapes: OverlayShape[] = [];
      let liveActiveWindow: WindowInfo | null = selectedWin;
      let lastLivePromptHint = "";
      let fellBackToUniversal = false;

      abortedRef.current = false;
      openaiRealtimeRef.current = session;
      audioRef.current = audio;

      const fallbackFromOpenAiRealtime = (reasonText: string) => {
        if (fellBackToUniversal) return;
        fellBackToUniversal = true;
        stopAllVoice();
        const fallbackLabel = resolveSttBackend(configRef.current).label;
        pushLog({
          kind: "safety",
          title: `Switched to ${fallbackLabel}`,
          detail: `OpenAI Realtime unavailable (${reasonText}) — listening with WASAPI mic instead.`,
        });
        void startUniversalVoiceCapture(`Listening (${fallbackLabel}) — speak now...`);
      };

      if (overfly.isTauriRuntime()) {
        const snap = await overfly.beginSessionTurn(mode);
        liveGenerationRef.current = snap.generation_id;
        setSessionSnapshot(snap);
      }

      session.connect({
        config,
        systemPrompt: buildSystemPrompt(
          mode,
          selectedWin ? `${selectedWin.exe_name} — ${selectedWin.title}` : "Primary desktop",
          0,
          {
            cdpConnected: Boolean(cdpStatus?.connected),
            allowTerminals: config.allowDeveloperTerminals,
          },
        ),
        tools: getToolsForMode(mode, {
          cdpConnected: Boolean(cdpStatus?.connected),
          allowTerminals: config.allowDeveloperTerminals,
        }),
        onAudioPcm24k: (pcm) => audio.playPcm24k(pcm),
        onInputTranscript: (txt) => {
          lastLivePromptHint = txt;
          setVoiceInterim(false);
          setPrompt(txt);
          pushLog({
            kind: "user",
            title: "Heard (OpenAI Realtime)",
            detail: txt,
            mode: modeRef.current,
          });
        },
        onText: (txt) =>
          pushLog({
            kind: "assistant",
            title: "OpenAI Realtime",
            detail: txt,
            mode: modeRef.current,
          }),
        onInterrupted: () => {
          audio.interruptPlayback();
          pushLog({ kind: "safety", title: "Voice barge-in — interrupted OpenAI Realtime" });
        },
        onStatus: (status) => {
          setStepStatus(status);
          pushLog({ kind: "tool", title: status, mode: modeRef.current });
        },
        onError: (err) => {
          if (!session.isReady()) {
            fallbackFromOpenAiRealtime(err);
            return;
          }
          pushLog({ kind: "error", title: "OpenAI Realtime error", detail: err });
          stopAllVoice();
        },
        onClose: ({ code, reason, wasReady }) => {
          if (!wasReady) {
            fallbackFromOpenAiRealtime(reason || `WebSocket closed (${code})`);
            return;
          }
          stopAllVoice();
          if (code !== 1000) {
            pushLog({
              kind: "error",
              title: "OpenAI Realtime disconnected",
              detail: reason || `WebSocket closed with code ${code}`,
            });
          } else {
            pushLog({ kind: "safety", title: "OpenAI Realtime session ended" });
          }
        },
        onToolCalls: async (calls) => {
          const responses: Array<{ id: string; name: string; output: string }> = [];
          const activeMode = modeRef.current;
          const activeCfg = configRef.current;
          for (const call of calls) {
            const guarded = await runGuardedToolCall({
              call,
              mode: activeMode,
              promptHint: lastLivePromptHint,
              confirmRiskyActions: activeCfg.confirmRiskyActions,
              selectedWindow: selectedWin,
              activeWindow: liveActiveWindow,
              lastFrame: latestFrameRef.current,
              lastUiTree: latestUiTreeRef.current,
              repeatGuard: liveRepeatGuard,
              turnShapes: liveTurnShapes,
              generationId: liveGenerationRef.current,
              stepPrefix: "Realtime · ",
              logTitlePrefix: "Realtime: ",
              callbacks: {
                onLog: pushLog,
                onFrame: updateFrame,
                onSomPreview: (url, count) => {
                  setSomDataUrl(url);
                  setSomCount(count);
                },
                onUiTree: updateUiTree,
                onOverlayPreview: setOverlayShapes,
                onStepStatus: setStepStatus,
                requestConfirmation,
                isAborted: () => abortedRef.current,
              },
            });
            liveActiveWindow = guarded.activeWindow;
            responses.push({ id: call.id, name: call.name, output: guarded.output });
            if (guarded.status === "stopped") {
              abortedRef.current = true;
              session.sendToolResponse(responses);
              stopAllVoice();
              return;
            }
          }
          setStepStatus(null);
          session.sendToolResponse(responses);
        },
      });

      try {
        await audio.startMic({
          onPcm16kChunk: (chunk) => session.sendAudioChunk16k(chunk),
          onLevel: setVoiceLevel,
          onDeviceSwitched: (role) =>
            pushLog({ kind: "tool", title: `Audio hotplug: switched ${role}`, mode: modeRef.current }),
        });
        if (fellBackToUniversal) return;
        setVoiceLive(true);
      } catch (e) {
        pushLog({
          kind: "error",
          title: "Microphone access denied",
          detail: e instanceof Error ? e.message : String(e),
        });
        stopAllVoice();
      }
      return;
    }

    // Path B: Universal Voice (works with Ollama, Groq, OpenRouter, OpenAI, Anthropic, offline Windows Speech!)
    await startUniversalVoiceCapture();
  };

  toggleVoiceRef.current = () => {
    void handleToggleVoice();
  };

  const handleExpandFromPuck = useCallback(() => {
    setBarExpanded(true);
    if (overfly.isTauriRuntime()) {
      void getCurrentWindow().setFocus().catch(() => {});
    }
    window.setTimeout(() => {
      promptInputRef.current?.focus();
      promptInputRef.current?.select();
    }, 55);
  }, []);

  const handleCollapseToPuck = useCallback(() => {
    setMenuOpen(false);
    setTickerDismissed(true);
    setBarExpanded(false);
  }, []);

  const handleToggleMenu = useCallback(() => {
    if (!overfly.isTauriRuntime()) {
      setMenuOpensUp(hudDock === "bottom_right" || hudDock === "bottom_center");
      setMenuOpen((v) => !v);
      return;
    }
    if (menuTransitionRef.current) return;
    // Open dedicated native Win32 layered popup menu — NEVER resizes the bar HWND (0% flicker!)
    menuTransitionRef.current = true;
    void overfly
      .showBarMenu(hudTheme)
      .then((choice) => {
        if (choice === "settings") {
          setSettingsOpen(true);
        } else if (choice === "inspector") {
          setStudioOpen(true);
          setBarExpanded(true);
          void refreshWindows();
        } else if (choice === "quit") {
          void handleCloseApp();
        }
      })
      .catch(() => {})
      .finally(() => {
        menuTransitionRef.current = false;
      });
  }, [hudDock, hudTheme, refreshWindows]);

  const pillAuraClass = safety?.emergency_stopped || safety?.human_paused
    ? "aura-stop"
    : voiceLive
      ? "aura-live"
      : isBusy
        ? mode === "act"
          ? "aura-act"
          : "aura-guide"
        : "";

  const dockAnchorClass = menuOpensUp ? "dock-bottom" : "dock-top";
  const menuDockClass = showMenuOverlay ? "is-menu-open" : "";

  const commandPillEl = (
    <CommandPill
      mode={mode}
      onModeChange={setMode}
      provider={config.provider}
      voiceBackendLabel={voiceBackendLabel}
      promptInputRef={promptInputRef}
      prompt={prompt}
      onPromptChange={setPrompt}
      onSubmit={handleSubmit}
      onStop={handleStop}
      onToggleVoice={handleToggleVoice}
      onOpenSettings={() => {
        setMenuOpen(false);
        setSettingsOpen(true);
      }}
      onResetSafety={handleResetSafety}
      studioOpen={studioOpen}
      onToggleStudio={() => {
        setMenuOpen(false);
        setStudioOpen((v) => !v);
        setBarExpanded(true);
        void refreshWindows();
      }}
      onCollapseToPuck={handleCollapseToPuck}
      onCloseApp={handleCloseApp}
      menuOpen={menuOpen}
      onToggleMenu={handleToggleMenu}
      onCloseMenu={handleCloseMenu}
      isBusy={isBusy}
      stepStatus={stepStatus}
      voiceLive={voiceLive}
      voiceInterim={voiceInterim}
      voiceLevel={voiceLevel}
      justCompleted={justCompleted}
      safety={safety}
      hudStyle={hudStyle}
      hudTheme={hudTheme}
      hudMark={hudMark}
      needsAiSetup={needsAiSetup}
    />
  );

  const overflowMenuEl = showMenuOverlay ? (
    <div className="bar-menu-wrap" onClick={(e) => e.stopPropagation()}>
      <BarOverflowMenu
        onOpenSettings={() => {
          setMenuOpen(false);
          setSettingsOpen(true);
        }}
        onOpenInspector={() => {
          setMenuOpen(false);
          setStudioOpen(true);
          setBarExpanded(true);
          void refreshWindows();
        }}
        onQuit={handleCloseApp}
      />
    </div>
  ) : null;

  return (
    <div
      className={`overfly-shell ${
        studioOpen ? "is-studio" : showPuckMode ? "is-puck" : `is-pill ${dockAnchorClass}`
      } ${pillAuraClass} ${menuDockClass}`}
      data-hud-theme={hudTheme}
      onClick={showMenuOverlay ? () => setMenuOpen(false) : undefined}
    >
      {showPuckMode ? (
        <FloatingPuck
          hudStyle={hudStyle}
          hudTheme={hudTheme}
          hudMark={hudMark}
          isBusy={isBusy}
          voiceLive={voiceLive}
          voiceLevel={voiceLevel}
          justCompleted={justCompleted}
          stepStatus={stepStatus}
          safety={safety}
          onExpand={handleExpandFromPuck}
          onStop={handleStop}
          onToggleVoice={handleToggleVoice}
          onResetSafety={handleResetSafety}
        />
      ) : studioOpen ? (
        commandPillEl
      ) : (
        <>
          {showMenuOverlay && menuOpensUp && overflowMenuEl}
          <div
            className={`pill-card ${pillAuraClass}`}
            onClick={(e) => {
              if (showMenuOverlay) e.stopPropagation();
            }}
          >
            {commandPillEl}
            {showPillTicker && (
              <div
                className={`pill-ticker ticker-${showFirstRunSetup ? "tool" : (latestLog?.kind ?? "tool")}`}
              >
                {showFirstRunSetup ? (
                  <>
                    <div className="pill-ticker-copy">
                      <strong className="pill-ticker-title">10-second setup</strong>
                      <span className="pill-ticker-detail">
                        Connect free local Ollama or paste any API key — Gemini, OpenAI, Claude,
                        OpenRouter, Groq
                      </span>
                    </div>
                    <div className="pill-ticker-actions">
                      <button
                        type="button"
                        className="tool-chip"
                        onClick={() => setSettingsOpen(true)}
                      >
                        Connect AI
                      </button>
                      <button
                        type="button"
                        className="icon-btn tiny-close"
                        onClick={() => setSetupPromptDismissed(true)}
                        aria-label="Dismiss setup prompt"
                        title="Dismiss"
                      >
                        <X size={13} aria-hidden="true" />
                      </button>
                    </div>
                  </>
                ) : (
                  <>
                    <div className="pill-ticker-copy">
                      <strong className="pill-ticker-title">
                        {latestLog?.title ?? "HUD active"}
                      </strong>
                      {latestLog?.detail && (
                        <span className="pill-ticker-detail">{latestLog.detail}</span>
                      )}
                    </div>
                    <div className="pill-ticker-actions">
                      {overlayShapes.length > 0 && (
                        <button type="button" className="tool-chip" onClick={handleClearOverlay}>
                          Clear
                        </button>
                      )}
                      {latestLog?.kind === "error" && (
                        <>
                          {/401|402|credits|api key|authentication|settings|model_not_found/i.test(
                            latestLog.detail ?? "",
                          ) && (
                            <button
                              type="button"
                              className="tool-chip"
                              onClick={() => setSettingsOpen(true)}
                            >
                              Settings
                            </button>
                          )}
                          <button
                            type="button"
                            className="tool-chip"
                            onClick={() => {
                              const activeModel =
                                config.provider === "gemini"
                                  ? config.geminiModel
                                  : config.provider === "openai"
                                    ? config.openaiModel
                                    : config.provider === "anthropic"
                                      ? config.anthropicModel
                                      : config.provider === "ollama"
                                        ? config.ollamaModel
                                        : config.customModel;
                              const summary = redactSecrets(
                                [
                                  `Provider: ${config.provider} (${config.provider === "custom" ? config.customPreset : ""}) | Model: ${activeModel} | Mode: ${mode}`,
                                  ...logs
                                    .slice(0, 8)
                                    .map(
                                      (l) =>
                                        `[${l.timestamp}] ${l.kind.toUpperCase()} ${l.title}${l.detail ? ` — ${l.detail}` : ""}`,
                                    ),
                                ].join("\n"),
                              );
                              void navigator.clipboard?.writeText(summary);
                            }}
                          >
                            Copy
                          </button>
                        </>
                      )}
                      <button
                        type="button"
                        className="icon-btn tiny-close"
                        onClick={() => setTickerDismissed(true)}
                        aria-label="Hide status"
                        title="Dismiss"
                      >
                        <X size={13} aria-hidden="true" />
                      </button>
                    </div>
                  </>
                )}
              </div>
            )}
          </div>
          {showMenuOverlay && !menuOpensUp && overflowMenuEl}
        </>
      )}

      {studioOpen && needsAiSetup && !setupPromptDismissed && (
        <div className="pill-ticker ticker-tool" style={{ borderBottom: "1px solid var(--border-subtle)" }}>
          <div className="pill-ticker-copy">
            <strong className="pill-ticker-title">10-second setup</strong>
            <span className="pill-ticker-detail">
              Connect free local Ollama or paste any API key — Gemini, OpenAI, Claude, OpenRouter,
              Groq
            </span>
          </div>
          <div className="pill-ticker-actions">
            <button type="button" className="tool-chip" onClick={() => setSettingsOpen(true)}>
              Connect AI
            </button>
            <button
              type="button"
              className="icon-btn tiny-close"
              onClick={() => setSetupPromptDismissed(true)}
              aria-label="Dismiss setup prompt"
              title="Dismiss"
            >
              <X size={13} aria-hidden="true" />
            </button>
          </div>
        </div>
      )}

      {studioOpen && (
        <main className="workspace-split">
          <LiveViewport
            windows={windows}
            selectedHwnd={selectedHwnd}
            onSelectWindow={setSelectedHwnd}
            onRefreshWindows={refreshWindows}
            onCaptureNow={handleCaptureNow}
            onInspectTree={handleInspectTree}
            onTestOverlay={handleTestOverlay}
            onTestReviewBar={handleTestReviewBar}
            onLaunchCdpBrowser={handleLaunchCdpBrowser}
            onClearOverlay={handleClearOverlay}
            frame={frame}
            somDataUrl={somDataUrl}
            somCount={somCount}
            uiTree={uiTree}
            overlayShapes={overlayShapes}
            sessionSnapshot={sessionSnapshot}
            audioProbe={audioProbe}
            platformInfo={platformInfo}
            cdpStatus={cdpStatus}
            codingClis={codingClis}
            indexedAppsCount={indexedAppsCount}
          />

          <ActionTimeline entries={logs} onClear={() => setLogs([])} />
        </main>
      )}

      <ApprovalModal request={pendingConfirm} onDecision={handleConfirmDecision} />
      <SettingsDrawer
        open={settingsOpen}
        config={config}
        onChange={handleConfigChange}
        onClose={() => {
          setSettingsOpen(false);
          if (!hasAnyCloudApiKey(configRef.current)) {
            void probeLocalOllama(configRef.current.ollamaBaseUrl);
          }
        }}
      />
    </div>
  );
}

export default App;
