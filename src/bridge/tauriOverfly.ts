import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  ActionBaseline,
  ActionVerification,
  CapturedFrame,
  HudLayout,
  NativeReviewResult,
  ObservedTarget,
  OverlayBox,
  OverlayShape,
  PointElementInfo,
  SafetyState,
  SessionSnapshot,
  UiTreeSnapshot,
  WindowInfo,
  WindowRect,
} from "../types/overfly";

export interface ProxyHttpResponse {
  status: number;
  body: string;
}

export const isTauriRuntime = (): boolean =>
  typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

export interface MonitorInfo {
  index: number;
  name: string;
  rect: WindowRect;
  work_rect: WindowRect;
  dpi: number;
  scale_factor: number;
  is_primary: boolean;
}

export async function listMonitors(): Promise<MonitorInfo[]> {
  return invoke<MonitorInfo[]>("list_monitors");
}

export async function listWindows(): Promise<WindowInfo[]> {
  return invoke<WindowInfo[]>("list_windows");
}

export async function getForegroundWindow(): Promise<WindowInfo | null> {
  return invoke<WindowInfo | null>("get_foreground_window");
}

export async function openUrl(
  url: string,
  browser?: string,
  expectedGeneration?: number | null,
): Promise<string> {
  return invoke<string>("open_url", {
    url,
    browser: browser ?? null,
    expectedGeneration: expectedGeneration ?? null,
  });
}

export async function activateWindow(
  hwnd: number,
  expectedGeneration?: number | null,
): Promise<WindowInfo> {
  return invoke<WindowInfo>("activate_window", {
    hwnd,
    expectedGeneration: expectedGeneration ?? null,
  });
}

export type WindowControlAction =
  | "minimize"
  | "maximize"
  | "restore"
  | "snap_left"
  | "snap_right"
  | "close";

export async function windowControl(
  hwnd: number,
  action: WindowControlAction,
  expectedGeneration?: number | null,
): Promise<string> {
  return invoke<string>("window_control", {
    hwnd,
    action,
    expectedGeneration: expectedGeneration ?? null,
  });
}

export async function restoreTargetFocus(): Promise<WindowInfo | null> {
  return invoke<WindowInfo | null>("restore_target_focus");
}

export interface InstalledApp {
  name: string;
  target: string;
  source: string;
}

export async function launchApp(
  executable: string,
  expectedGeneration?: number | null,
): Promise<string> {
  return invoke<string>("launch_app", {
    executable,
    expectedGeneration: expectedGeneration ?? null,
  });
}

export type StandardUserFolder = "desktop" | "downloads" | "documents" | "pictures" | "home";

export async function openFolder(
  folder: StandardUserFolder,
  expectedGeneration?: number | null,
): Promise<string> {
  return invoke<string>("open_folder", {
    folder,
    expectedGeneration: expectedGeneration ?? null,
  });
}

export async function listInstalledApps(refresh = false): Promise<InstalledApp[]> {
  return invoke<InstalledApp[]>("list_installed_apps", { refresh });
}

export async function captureWindow(
  hwnd: number,
  maxWidth = 1280,
  jpegQuality = 76,
): Promise<CapturedFrame> {
  return invoke<CapturedFrame>("capture_window", { hwnd, maxWidth, jpegQuality });
}

export async function captureDesktop(
  maxWidth = 1280,
  jpegQuality = 74,
): Promise<CapturedFrame> {
  return invoke<CapturedFrame>("capture_desktop", { maxWidth, jpegQuality });
}

export async function captureZoomCrop(params: {
  x: number;
  y: number;
  radiusPx?: number;
  outSize?: number;
  jpegQuality?: number;
}): Promise<CapturedFrame> {
  return invoke<CapturedFrame>("capture_zoom_crop", {
    x: Math.round(params.x),
    y: Math.round(params.y),
    radiusPx: params.radiusPx ?? 220,
    outSize: params.outSize ?? 768,
    jpegQuality: params.jpegQuality ?? 86,
  });
}

export async function observeTarget(params?: {
  hwnd?: number | null;
  annotateSom?: boolean;
  maxWidth?: number;
  jpegQuality?: number;
}): Promise<ObservedTarget> {
  return invoke<ObservedTarget>("observe_target", {
    hwnd: params?.hwnd ?? null,
    annotateSom: params?.annotateSom ?? true,
    maxWidth: params?.maxWidth ?? 1280,
    jpegQuality: params?.jpegQuality ?? 76,
  });
}

export async function locateElement(hwnd: number, elementIndex: number): Promise<WindowRect> {
  return invoke<WindowRect>("locate_element", { hwnd, elementIndex });
}

export async function inspectPointElement(x: number, y: number): Promise<PointElementInfo> {
  return invoke<PointElementInfo>("inspect_point_element", {
    x: Math.round(x),
    y: Math.round(y),
  });
}

export async function captureActionBaseline(roiX: number, roiY: number): Promise<ActionBaseline> {
  return invoke<ActionBaseline>("capture_action_baseline", {
    roiX: Math.round(roiX),
    roiY: Math.round(roiY),
  });
}

export async function settleAndVerify(
  baseline: ActionBaseline,
  maxWaitMs = 420,
): Promise<ActionVerification> {
  return invoke<ActionVerification>("settle_and_verify", {
    baseline,
    maxWaitMs,
  });
}

export async function getUiTree(
  hwnd: number,
  maxElements = 160,
  disableDiff = false,
): Promise<UiTreeSnapshot> {
  return invoke<UiTreeSnapshot>("get_ui_tree", { hwnd, maxElements, disableDiff });
}

export async function clickPoint(params: {
  hwnd?: number;
  x: number;
  y: number;
  relativeToWindow?: boolean;
  button?: "left" | "right" | "middle";
  clickCount?: number;
  expectedGeneration?: number | null;
}): Promise<void> {
  return invoke("click_point", {
    hwnd: params.hwnd ?? null,
    x: Math.round(params.x),
    y: Math.round(params.y),
    relativeToWindow: params.relativeToWindow ?? true,
    button: params.button ?? "left",
    clickCount: params.clickCount ?? 1,
    expectedGeneration: params.expectedGeneration ?? null,
  });
}

export async function clickElement(
  hwnd: number,
  elementIndex: number,
  button: "left" | "right" | "middle" = "left",
  clickCount = 1,
  expectedGeneration?: number | null,
): Promise<string> {
  return invoke<string>("click_element", {
    hwnd,
    elementIndex,
    button,
    clickCount,
    expectedGeneration: expectedGeneration ?? null,
  });
}

export async function setElementValue(
  hwnd: number,
  elementIndex: number,
  value: string,
  expectedGeneration?: number | null,
): Promise<void> {
  return invoke("set_element_value", {
    hwnd,
    elementIndex,
    value,
    expectedGeneration: expectedGeneration ?? null,
  });
}

export async function moveMouse(params: {
  hwnd?: number;
  x: number;
  y: number;
  relativeToWindow?: boolean;
  expectedGeneration?: number | null;
}): Promise<void> {
  return invoke("move_mouse", {
    hwnd: params.hwnd ?? null,
    x: Math.round(params.x),
    y: Math.round(params.y),
    relativeToWindow: params.relativeToWindow ?? true,
    expectedGeneration: params.expectedGeneration ?? null,
  });
}

export async function scrollAt(params: {
  hwnd?: number;
  x: number;
  y: number;
  deltaX: number;
  deltaY: number;
  relativeToWindow?: boolean;
  expectedGeneration?: number | null;
}): Promise<void> {
  return invoke("scroll_at", {
    hwnd: params.hwnd ?? null,
    x: Math.round(params.x),
    y: Math.round(params.y),
    deltaX: Math.round(params.deltaX),
    deltaY: Math.round(params.deltaY),
    relativeToWindow: params.relativeToWindow ?? true,
    expectedGeneration: params.expectedGeneration ?? null,
  });
}

export async function dragPoints(params: {
  hwnd?: number;
  fromX: number;
  fromY: number;
  toX: number;
  toY: number;
  relativeToWindow?: boolean;
  expectedGeneration?: number | null;
}): Promise<void> {
  return invoke("drag_points", {
    hwnd: params.hwnd ?? null,
    fromX: Math.round(params.fromX),
    fromY: Math.round(params.fromY),
    toX: Math.round(params.toX),
    toY: Math.round(params.toY),
    relativeToWindow: params.relativeToWindow ?? true,
    expectedGeneration: params.expectedGeneration ?? null,
  });
}

export async function typeText(
  text: string,
  hwnd?: number,
  expectedGeneration?: number | null,
): Promise<void> {
  return invoke("type_text", {
    hwnd: hwnd ?? null,
    text,
    expectedGeneration: expectedGeneration ?? null,
  });
}

export async function pressKey(
  key: string,
  hwnd?: number,
  expectedGeneration?: number | null,
): Promise<void> {
  return invoke("press_key", {
    hwnd: hwnd ?? null,
    key,
    expectedGeneration: expectedGeneration ?? null,
  });
}

export async function pasteText(
  text: string,
  hwnd?: number,
  expectedGeneration?: number | null,
): Promise<void> {
  return invoke("paste_text", {
    hwnd: hwnd ?? null,
    text,
    expectedGeneration: expectedGeneration ?? null,
  });
}

export async function pasteRich(
  text: string,
  format: "text" | "md" | "html" = "text",
  hwnd?: number,
  expectedGeneration?: number | null,
): Promise<string> {
  return invoke<string>("paste_rich", {
    hwnd: hwnd ?? null,
    text,
    format,
    expectedGeneration: expectedGeneration ?? null,
  });
}

export async function setOverlay(
  boxes: OverlayBox[],
  banner?: string,
  mode?: "guide" | "act" | "stop",
): Promise<void> {
  return invoke("set_overlay", { boxes, banner: banner ?? null, mode: mode ?? "guide" });
}

export async function setOverlayShapes(
  shapes: OverlayShape[],
  banner?: string,
  mode?: "guide" | "act" | "stop",
): Promise<void> {
  return invoke("set_overlay_shapes", { shapes, banner: banner ?? null, mode: mode ?? "guide" });
}

export async function clearOverlay(): Promise<void> {
  return invoke("clear_overlay");
}

export async function setHudLayout(
  layout: HudLayout,
  dock?: "bottom_center" | "bottom_right" | "top_center",
): Promise<boolean> {
  if (!isTauriRuntime()) return dock !== "top_center";
  return invoke<boolean>("set_hud_layout", { layout, dock: dock ?? null });
}

export async function showBarMenu(
  theme: "raycast" | "spotlight" | "fluent" | "nothing",
): Promise<"settings" | "inspector" | "quit" | null> {
  if (!isTauriRuntime()) return null;
  const res = await invoke<string | null>("show_bar_menu", { theme });
  if (res === "settings" || res === "inspector" || res === "quit") return res;
  return null;
}

export async function setTurnActive(active: boolean): Promise<SafetyState> {
  return invoke<SafetyState>("set_turn_active", { active });
}

export async function resetSafetyStop(): Promise<SafetyState> {
  return invoke<SafetyState>("reset_safety_stop");
}

export async function getSafetyState(): Promise<SafetyState> {
  return invoke<SafetyState>("get_safety_state");
}

export async function setAllowTerminals(allow: boolean): Promise<boolean> {
  return invoke<boolean>("set_allow_terminals", { allow });
}

export interface AudioDeviceProbe {
  has_microphone: boolean;
  has_speaker: boolean;
}

export interface VoiceUtteranceReadyPayload {
  wav_base64: string;
  duration_ms: number;
}

export async function voiceProbeDevices(): Promise<AudioDeviceProbe> {
  return invoke<AudioDeviceProbe>("voice_probe_devices");
}

export async function voiceStartUtterance(liveLocalStt = false): Promise<void> {
  return invoke("voice_start_utterance", { liveLocalStt });
}

export async function voiceStartContinuous(liveLocalStt = false): Promise<void> {
  return invoke("voice_start_continuous", { liveLocalStt });
}

export async function voiceSetTtsSpeaking(speaking: boolean): Promise<void> {
  if (!isTauriRuntime()) return;
  return invoke("voice_set_tts_speaking", { speaking });
}

export async function voiceAllowsActivity(): Promise<boolean> {
  if (!isTauriRuntime()) return true;
  return invoke<boolean>("voice_allows_activity");
}

export async function voiceStopUtterance(): Promise<void> {
  return invoke("voice_stop_utterance");
}

export async function voiceCancel(): Promise<void> {
  return invoke("voice_cancel");
}

export async function voiceLiveStart(): Promise<void> {
  return invoke("voice_live_start");
}

export async function voiceLivePlayPcm24k(base64Pcm: string): Promise<void> {
  return invoke("voice_live_play_pcm24k", { base64Pcm });
}

export async function voiceLiveInterruptPlayback(): Promise<void> {
  return invoke("voice_live_interrupt_playback");
}

export async function voiceLiveStop(): Promise<void> {
  return invoke("voice_live_stop");
}

export interface LocalTranscriptResult {
  text: string;
  confidence: number;
  matched_command: boolean;
  engine?: string | null;
}

export async function voiceTranscribeLocalWav(wavBase64: string): Promise<LocalTranscriptResult> {
  return invoke<LocalTranscriptResult>("voice_transcribe_local_wav", { wavBase64 });
}

export async function voiceWarmupLocalStt(): Promise<string> {
  if (!isTauriRuntime()) return "Browser Web Speech";
  return invoke<string>("voice_warmup_local_stt");
}

export interface PlatformInfo {
  os: string;
  arch: string;
  capture_backend: string;
  accessibility_backend: string;
  input_backend: string;
  audio_backend: string;
  cdp_bridge: boolean;
  terminal_bridge: boolean;
}

export interface CdpTab {
  id: string;
  title: string;
  url: string;
  ws_url: string;
  port: number;
}

export interface CdpStatus {
  connected: boolean;
  port: number | null;
  tab_count: number;
  active_title: string | null;
  active_url: string | null;
}

export interface CdpElement {
  index: number;
  tag: string;
  role: string;
  text: string;
  placeholder: string | null;
  href: string | null;
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface CdpPageSnapshot {
  port: number;
  tab_id: string;
  title: string;
  url: string;
  elements: CdpElement[];
  text_excerpt: string;
}

export interface CodingCliInfo {
  name: string;
  available: boolean;
  path: string | null;
}

export interface TerminalCommandResult {
  exit_code: number;
  stdout: string;
  stderr: string;
  duration_ms: number;
  timed_out: boolean;
  cwd: string;
}

export interface OverflyTomlConfig {
  source_path: string | null;
  speech: {
    mode?: string | null;
    model?: string | null;
    base_url?: string | null;
    hands_free?: boolean | null;
    speak_replies?: boolean | null;
  };
  brain: {
    provider?: string | null;
    model?: string | null;
    base_url?: string | null;
    custom_preset?: string | null;
    responses_api?: boolean | null;
    max_steps?: number | null;
  };
  motor: {
    confirm_risky_actions?: boolean | null;
    allow_developer_terminals?: boolean | null;
    live_fps?: number | null;
  };
  verify: {
    settle_timeout_ms?: number | null;
    confirm_drift_max_delta?: number | null;
  };
}

export async function secretsLoad(): Promise<Record<string, string>> {
  if (!isTauriRuntime()) return {};
  return invoke<Record<string, string>>("secrets_load");
}

export async function secretsSave(secrets: Record<string, string>): Promise<string> {
  if (!isTauriRuntime()) return "browser-preview";
  return invoke<string>("secrets_save", { secrets });
}

export async function loadOverflyConfig(): Promise<OverflyTomlConfig | null> {
  if (!isTauriRuntime()) return null;
  return invoke<OverflyTomlConfig>("load_overfly_config");
}

export async function getPlatformInfo(): Promise<PlatformInfo> {
  return invoke<PlatformInfo>("get_platform_info");
}

export async function cdpProbe(): Promise<CdpStatus> {
  return invoke<CdpStatus>("cdp_probe");
}

export async function cdpListTabs(): Promise<CdpTab[]> {
  return invoke<CdpTab[]>("cdp_list_tabs");
}

export async function cdpSwitchTab(
  tabId: string,
  expectedGeneration?: number | null,
): Promise<string> {
  return invoke<string>("cdp_switch_tab", {
    tabId,
    expectedGeneration: expectedGeneration ?? null,
  });
}

export async function cdpNewTab(
  url: string,
  expectedGeneration?: number | null,
): Promise<CdpTab> {
  return invoke<CdpTab>("cdp_new_tab", {
    url,
    expectedGeneration: expectedGeneration ?? null,
  });
}

export async function cdpInspectPage(tabId?: string): Promise<CdpPageSnapshot> {
  return invoke<CdpPageSnapshot>("cdp_inspect_page", { tabId: tabId ?? null });
}

export async function cdpClick(
  index: number,
  tabId?: string,
  expectedGeneration?: number | null,
): Promise<string> {
  return invoke<string>("cdp_click", {
    index,
    tabId: tabId ?? null,
    expectedGeneration: expectedGeneration ?? null,
  });
}

export async function cdpType(
  index: number,
  text: string,
  submit = false,
  clear = true,
  tabId?: string,
  expectedGeneration?: number | null,
): Promise<string> {
  return invoke<string>("cdp_type", {
    index,
    text,
    submit,
    clear,
    tabId: tabId ?? null,
    expectedGeneration: expectedGeneration ?? null,
  });
}

export async function cdpNavigate(
  url: string,
  tabId?: string,
  expectedGeneration?: number | null,
): Promise<string> {
  return invoke<string>("cdp_navigate", {
    url,
    tabId: tabId ?? null,
    expectedGeneration: expectedGeneration ?? null,
  });
}

export async function cdpReadText(tabId?: string): Promise<string> {
  return invoke<string>("cdp_read_text", { tabId: tabId ?? null });
}

export async function cdpLaunchBrowser(browser?: string, startUrl?: string): Promise<string> {
  return invoke<string>("cdp_launch_browser", {
    browser: browser ?? null,
    startUrl: startUrl ?? null,
  });
}

export async function terminalProbeClis(): Promise<CodingCliInfo[]> {
  return invoke<CodingCliInfo[]>("terminal_probe_clis");
}

export async function terminalRunCommand(
  command: string,
  cwd?: string,
  timeoutSecs = 30,
  expectedGeneration?: number | null,
): Promise<TerminalCommandResult> {
  return invoke<TerminalCommandResult>("terminal_run_command", {
    command,
    cwd: cwd ?? null,
    timeoutSecs,
    expectedGeneration: expectedGeneration ?? null,
  });
}

export async function terminalLaunchCodingCli(params: {
  tool: string;
  prompt: string;
  cwd?: string;
  visibleTerminal?: boolean;
  expectedGeneration?: number | null;
}): Promise<string> {
  return invoke<string>("terminal_launch_coding_cli", {
    tool: params.tool,
    prompt: params.prompt,
    cwd: params.cwd ?? null,
    visibleTerminal: params.visibleTerminal ?? true,
    expectedGeneration: params.expectedGeneration ?? null,
  });
}

export async function subscribeVoiceEvents(handlers: {
  onLevel?: (level: number) => void;
  onSpeechStarted?: () => void;
  onInterimText?: (text: string) => void;
  onInterimWav?: (wavBase64: string) => void;
  onUtteranceReady?: (payload: VoiceUtteranceReadyPayload) => void;
  onUtteranceCancelled?: (reason: string) => void;
  onLiveMicPcm?: (pcmBase64: string) => void;
  onDeviceSwitched?: (role: string) => void;
  onError?: (message: string) => void;
}): Promise<() => void> {
  if (!isTauriRuntime()) return () => {};
  const unlisteners: UnlistenFn[] = [];
  if (handlers.onLevel) {
    unlisteners.push(
      await listen<number>("overfly://voice-level", (ev) => handlers.onLevel?.(ev.payload)),
    );
  }
  if (handlers.onSpeechStarted) {
    unlisteners.push(
      await listen<boolean>("overfly://voice-speech-started", () => handlers.onSpeechStarted?.()),
    );
  }
  if (handlers.onInterimText) {
    unlisteners.push(
      await listen<string>("overfly://voice-interim", (ev) => handlers.onInterimText?.(ev.payload)),
    );
  }
  if (handlers.onInterimWav) {
    unlisteners.push(
      await listen<string>("overfly://voice-interim-wav", (ev) =>
        handlers.onInterimWav?.(ev.payload),
      ),
    );
  }
  if (handlers.onUtteranceReady) {
    unlisteners.push(
      await listen<VoiceUtteranceReadyPayload>("overfly://voice-utterance-ready", (ev) =>
        handlers.onUtteranceReady?.(ev.payload),
      ),
    );
  }
  if (handlers.onUtteranceCancelled) {
    unlisteners.push(
      await listen<string>("overfly://voice-utterance-cancelled", (ev) =>
        handlers.onUtteranceCancelled?.(ev.payload),
      ),
    );
  }
  if (handlers.onLiveMicPcm) {
    unlisteners.push(
      await listen<string>("overfly://voice-live-pcm", (ev) => handlers.onLiveMicPcm?.(ev.payload)),
    );
  }
  if (handlers.onDeviceSwitched) {
    unlisteners.push(
      await listen<string>("overfly://voice-device-switched", (ev) =>
        handlers.onDeviceSwitched?.(ev.payload),
      ),
    );
  }
  if (handlers.onError) {
    unlisteners.push(
      await listen<string>("overfly://voice-error", (ev) => handlers.onError?.(ev.payload)),
    );
  }
  return () => {
    for (const u of unlisteners) u();
  };
}

export async function beginSessionTurn(mode: "guide" | "act"): Promise<SessionSnapshot> {
  return invoke<SessionSnapshot>("begin_session_turn", { mode });
}

export async function endSessionTurn(generationId: number): Promise<SessionSnapshot> {
  return invoke<SessionSnapshot>("end_session_turn", { generationId });
}

export async function interruptSession(reason?: string): Promise<SessionSnapshot> {
  return invoke<SessionSnapshot>("interrupt_session", { reason: reason ?? null });
}

export async function getSessionSnapshot(): Promise<SessionSnapshot> {
  return invoke<SessionSnapshot>("get_session_snapshot");
}

export async function requestNativeReview(req: {
  summary: string;
  reason: string;
  argsPreview?: string;
  timeoutSecs?: number;
}): Promise<NativeReviewResult> {
  return invoke<NativeReviewResult>("request_native_review", {
    req: {
      summary: req.summary,
      reason: req.reason,
      args_preview: req.argsPreview ?? null,
      timeout_secs: req.timeoutSecs ?? 12,
    },
  });
}

export async function proxyProviderHttp(req: {
  url: string;
  method: string;
  headers: Record<string, string>;
  body?: string;
}): Promise<ProxyHttpResponse> {
  if (isTauriRuntime()) {
    return invoke<ProxyHttpResponse>("proxy_provider_http", { req });
  }
  const res = await fetch(req.url, {
    method: req.method,
    headers: req.headers,
    body: req.body,
  });
  return { status: res.status, body: await res.text() };
}

export async function proxyProviderStream(
  req: {
    url: string;
    method: string;
    headers: Record<string, string>;
    body?: string;
  },
  onChunk?: (chunk: string) => void,
): Promise<ProxyHttpResponse> {
  if (isTauriRuntime()) {
    const streamId = `s_${Date.now()}_${Math.random().toString(36).slice(2, 8)}`;
    let unlisten: UnlistenFn | null = null;
    if (onChunk) {
      unlisten = await listen<{ stream_id: string; chunk: string }>(
        "overfly://llm-stream-chunk",
        (ev) => {
          if (ev.payload?.stream_id === streamId && ev.payload.chunk) {
            onChunk(ev.payload.chunk);
          }
        },
      );
    }
    try {
      return await invoke<ProxyHttpResponse>("proxy_provider_stream", { streamId, req });
    } finally {
      unlisten?.();
    }
  }

  const res = await fetch(req.url, {
    method: req.method,
    headers: req.headers,
    body: req.body,
  });
  if (!res.ok || !res.body || !onChunk) {
    return { status: res.status, body: await res.text() };
  }
  const reader = res.body.getReader();
  const decoder = new TextDecoder();
  let full = "";
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    const text = decoder.decode(value, { stream: true });
    if (text) {
      full += text;
      onChunk(text);
    }
  }
  const tail = decoder.decode();
  if (tail) {
    full += tail;
    onChunk(tail);
  }
  return { status: res.status, body: full };
}

export async function proxyProviderMultipart(req: {
  url: string;
  headers: Record<string, string>;
  fields: Record<string, string>;
  file_field: string;
  file_name: string;
  file_mime: string;
  file_base64: string;
}): Promise<ProxyHttpResponse> {
  if (isTauriRuntime()) {
    return invoke<ProxyHttpResponse>("proxy_provider_multipart", { req });
  }
  const binary = atob(req.file_base64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
  const form = new FormData();
  for (const [k, v] of Object.entries(req.fields)) form.append(k, v);
  form.append(req.file_field, new Blob([bytes], { type: req.file_mime }), req.file_name);
  const res = await fetch(req.url, {
    method: "POST",
    headers: req.headers,
    body: form,
  });
  return { status: res.status, body: await res.text() };
}

export async function subscribeSafetyEvents(handlers: {
  onEmergencyStop: (msg: string) => void;
  onHumanTakeover: (msg: string) => void;
  onSessionState?: (snap: SessionSnapshot) => void;
  onHotkeySummon?: (msg: string) => void;
  onHotkeyVoice?: (msg: string) => void;
  onTrayOpenSettings?: () => void;
  onTrayTogglePill?: () => void;
}): Promise<() => void> {
  if (!isTauriRuntime()) return () => {};
  const unlisteners: UnlistenFn[] = [];
  unlisteners.push(
    await listen<string>("overfly://emergency-stop", (ev) => handlers.onEmergencyStop(ev.payload)),
  );
  unlisteners.push(
    await listen<string>("overfly://human-takeover", (ev) => handlers.onHumanTakeover(ev.payload)),
  );
  if (handlers.onSessionState) {
    unlisteners.push(
      await listen<SessionSnapshot>("overfly://session-state", (ev) =>
        handlers.onSessionState?.(ev.payload),
      ),
    );
  }
  if (handlers.onHotkeySummon) {
    unlisteners.push(
      await listen<string>("overfly://hotkey-summon", (ev) =>
        handlers.onHotkeySummon?.(ev.payload),
      ),
    );
  }
  if (handlers.onHotkeyVoice) {
    unlisteners.push(
      await listen<string>("overfly://hotkey-voice", (ev) => handlers.onHotkeyVoice?.(ev.payload)),
    );
  }
  if (handlers.onTrayOpenSettings) {
    unlisteners.push(
      await listen<boolean>("overfly://tray-open-settings", () => handlers.onTrayOpenSettings?.()),
    );
  }
  if (handlers.onTrayTogglePill) {
    unlisteners.push(
      await listen<boolean>("overfly://tray-toggle-pill", () => handlers.onTrayTogglePill?.()),
    );
  }
  return () => {
    for (const u of unlisteners) u();
  };
}
