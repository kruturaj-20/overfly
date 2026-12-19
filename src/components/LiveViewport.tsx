import {
  Camera,
  Eye,
  Globe,
  Grid2x2,
  Layers,
  Mic,
  Monitor,
  RefreshCw,
  ShieldCheck,
  Sparkles,
  Terminal,
  TreePine,
} from "lucide-react";
import { useState } from "react";
import type {
  AudioDeviceProbe,
  CdpStatus,
  CodingCliInfo,
  PlatformInfo,
} from "../bridge/tauriOverfly";
import type {
  CapturedFrame,
  OverlayShape,
  SessionSnapshot,
  UiTreeSnapshot,
  WindowInfo,
} from "../types/overfly";

interface LiveViewportProps {
  windows: WindowInfo[];
  selectedHwnd: number | null;
  onSelectWindow: (hwnd: number | null) => void;
  onRefreshWindows: () => void;
  onCaptureNow: () => void;
  onInspectTree: () => void;
  onTestOverlay: () => void;
  onTestReviewBar: () => void;
  onLaunchCdpBrowser: () => void;
  onClearOverlay: () => void;
  frame: CapturedFrame | null;
  somDataUrl: string | null;
  somCount: number;
  uiTree: UiTreeSnapshot | null;
  overlayShapes: OverlayShape[];
  sessionSnapshot: SessionSnapshot | null;
  audioProbe: AudioDeviceProbe | null;
  platformInfo: PlatformInfo | null;
  cdpStatus: CdpStatus | null;
  codingClis: CodingCliInfo[];
  indexedAppsCount: number;
}

export function LiveViewport({
  windows,
  selectedHwnd,
  onSelectWindow,
  onRefreshWindows,
  onCaptureNow,
  onInspectTree,
  onTestOverlay,
  onTestReviewBar,
  onLaunchCdpBrowser,
  onClearOverlay,
  frame,
  somDataUrl,
  somCount,
  uiTree,
  overlayShapes,
  sessionSnapshot,
  audioProbe,
  platformInfo,
  cdpStatus,
  codingClis,
  indexedAppsCount,
}: LiveViewportProps) {
  const [tab, setTab] = useState<"som" | "vision" | "uia">("som");
  const selected = windows.find((w) => w.hwnd === selectedHwnd) ?? null;
  const activeImageSrc = tab === "som" && somDataUrl ? somDataUrl : frame?.data_url ?? null;
  const availableCodingAgents = codingClis
    .filter((c) => c.available && ["opencode", "claude", "codex", "aider", "gemini"].includes(c.name))
    .map((c) => c.name);

  return (
    <section className="viewport-panel" aria-label="Live target viewport">
      <div className="v3-status-strip" aria-label="Overfly V3 engine diagnostics">
        <span className="v3-chip v3-chip-ok">
          OS: {(platformInfo?.os ?? "desktop").toUpperCase()}
        </span>
        <span className="v3-chip v3-chip-ok">
          Owner: {sessionSnapshot?.state ?? "idle"}
          {sessionSnapshot ? ` · gen #${sessionSnapshot.generation_id}` : ""}
        </span>
        <span className={`v3-chip ${frame?.capture_method.includes("DXGI") ? "v3-chip-ok" : ""}`}>
          Capture: {frame ? `${frame.capture_method} (${frame.capture_ms}ms)` : "DXGI-DD ready"}
        </span>
        <span className={`v3-chip ${somCount > 0 ? "v3-chip-ok" : ""}`}>
          SoM: {somCount > 0 ? `${somCount} tags` : "ready"}
        </span>
        <span className={`v3-chip ${cdpStatus?.connected ? "v3-chip-ok" : ""}`}>
          <Globe size={11} aria-hidden="true" />
          {cdpStatus?.connected
            ? `CDP: :${cdpStatus.port ?? 9222} (${cdpStatus.tab_count} tab${cdpStatus.tab_count === 1 ? "" : "s"})`
            : "CDP: standby"}
        </span>
        <span className={`v3-chip ${audioProbe?.has_microphone ? "v3-chip-ok" : ""}`}>
          <Mic size={11} aria-hidden="true" />
          {audioProbe
            ? audioProbe.has_microphone
              ? "WASAPI + Ducking"
              : "No mic detected"
            : "WASAPI"}
        </span>
        <span className={`v3-chip ${availableCodingAgents.length > 0 ? "v3-chip-ok" : ""}`}>
          <Terminal size={11} aria-hidden="true" />
          {availableCodingAgents.length > 0
            ? `CLIs: ${availableCodingAgents.join(", ")}`
            : "CLIs: none"}
        </span>
        <span className="v3-chip">Apps: {indexedAppsCount}</span>
      </div>

      <div className="panel-toolbar">
        <div className="window-picker-group">
          <Monitor size={14} className="muted-icon" aria-hidden="true" />
          <select
            className="window-select"
            aria-label="Target window"
            value={selectedHwnd ?? ""}
            onChange={(e) => onSelectWindow(e.target.value ? Number(e.target.value) : null)}
          >
            <option value="">Primary desktop (full screen)</option>
            {windows.map((w) => (
              <option key={w.hwnd} value={w.hwnd} disabled={Boolean(w.blocked_reason)}>
                {w.exe_name} — {w.title.slice(0, 52)}
                {w.blocked_reason ? " [Blocked]" : ""}
              </option>
            ))}
          </select>
          <button
            type="button"
            className="tool-chip"
            onClick={onRefreshWindows}
            title="Refresh open Windows list"
          >
            <RefreshCw size={13} aria-hidden="true" />
          </button>
        </div>

        <div className="toolbar-actions">
          <button
            type="button"
            className="tool-chip"
            onClick={onCaptureNow}
            title="Capture screen via DXGI/PrintWindow + UIA + Set-of-Marks [1..N] tags"
          >
            <Camera size={13} aria-hidden="true" />
            Observe (SoM)
          </button>
          <button
            type="button"
            className="tool-chip"
            onClick={onLaunchCdpBrowser}
            title="Launch Chrome/Edge with CDP enabled on port 9222 for live DOM inspection & clicking"
          >
            <Globe size={13} aria-hidden="true" />
            Chrome (CDP)
          </button>
          <button
            type="button"
            className="tool-chip"
            onClick={onInspectTree}
            disabled={!selectedHwnd}
          >
            <TreePine size={13} aria-hidden="true" />
            UI tree
          </button>
          <button type="button" className="tool-chip" onClick={onTestOverlay}>
            <Sparkles size={13} aria-hidden="true" />
            Test overlay
          </button>
          <button
            type="button"
            className="tool-chip"
            onClick={onTestReviewBar}
            title="Preview the Phase B Native Win32 Inline Review Bar (Confirm / Cancel / Stop)"
          >
            <ShieldCheck size={13} aria-hidden="true" />
            Test review bar
          </button>
          {overlayShapes.length > 0 && (
            <button type="button" className="tool-chip" onClick={onClearOverlay}>
              Clear HUD
            </button>
          )}
        </div>
      </div>

      <div className="view-tabs" role="tablist" aria-label="Observation inspector">
        <button
          type="button"
          role="tab"
          aria-selected={tab === "som"}
          className={`view-tab ${tab === "som" ? "is-active" : ""}`}
          onClick={() => setTab("som")}
        >
          <Grid2x2 size={13} aria-hidden="true" />
          Set-of-Marks ({somCount})
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === "vision"}
          className={`view-tab ${tab === "vision" ? "is-active" : ""}`}
          onClick={() => setTab("vision")}
        >
          <Eye size={13} aria-hidden="true" />
          Raw screen
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === "uia"}
          className={`view-tab ${tab === "uia" ? "is-active" : ""}`}
          onClick={() => setTab("uia")}
        >
          <Layers size={13} aria-hidden="true" />
          UI Automation ({uiTree?.elements.length ?? 0})
        </button>
        {frame && (
          <span className="telemetry-inline">
            {frame.capture_method} / {frame.width}×{frame.height} / {frame.capture_ms}ms
          </span>
        )}
      </div>

      <div className="viewport-stage">
        {tab === "som" || tab === "vision" ? (
          activeImageSrc ? (
            <div className="frame-container">
              <img
                src={activeImageSrc}
                alt={
                  tab === "som" && somDataUrl
                    ? `Set-of-Marks annotated view (${somCount} numbered tags)`
                    : selected
                      ? `Captured window ${selected.title}`
                      : "Captured Windows desktop"
                }
                className="captured-img"
              />
            </div>
          ) : (
            <div className="empty-stage">
              <p className="empty-title">No frame observed yet</p>
              <p className="empty-sub">
                Click Observe (SoM) above to run V3 DXGI/PrintWindow capture + UIA + Set-of-Marks [1..N] tagging, or click Test review bar to preview the native Win32 confirmation bar.
              </p>
            </div>
          )
        ) : uiTree ? (
          <div className="uia-scroll">
            {uiTree.focused_element && (
              <div className="focused-banner">
                Focused: <code>{uiTree.focused_element}</code>
              </div>
            )}
            <pre className="uia-tree">{uiTree.formatted_tree || "No UIA controls reported."}</pre>
          </div>
        ) : (
          <div className="empty-stage">
            <p className="empty-title">UI Automation tree not loaded</p>
            <p className="empty-sub">
              Click Observe (SoM) or select a window and click UI tree to inspect indexed clickable controls.
            </p>
          </div>
        )}
      </div>
    </section>
  );
}
