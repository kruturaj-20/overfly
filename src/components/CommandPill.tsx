import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  CornerDownLeft,
  Mic,
  MoreHorizontal,
  PanelBottomClose,
  Settings,
  ShieldOff,
  Square,
} from "lucide-react";
import {
  useEffect,
  useRef,
  type FormEvent,
  type KeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  type RefObject,
} from "react";
import * as overfly from "../bridge/tauriOverfly";
import type {
  AgentMode,
  HudMark,
  HudStyle,
  HudTheme,
  ProviderId,
  SafetyState,
} from "../types/overfly";
import { MiniCompanionFace, OverflyMark, type CompanionMood } from "./OverflyMark";

interface CommandPillProps {
  mode: AgentMode;
  onModeChange: (m: AgentMode) => void;
  provider: ProviderId;
  voiceBackendLabel: string;
  promptInputRef?: RefObject<HTMLInputElement | null>;
  prompt: string;
  onPromptChange: (v: string) => void;
  onSubmit: () => void;
  onStop: () => void;
  onToggleVoice: () => void;
  onOpenSettings: () => void;
  onResetSafety: () => void;
  studioOpen: boolean;
  onToggleStudio: () => void;
  onCollapseToPuck: () => void;
  onCloseApp: () => void;
  menuOpen: boolean;
  onToggleMenu: () => void;
  onCloseMenu: () => void;
  isBusy: boolean;
  stepStatus: string | null;
  voiceLive: boolean;
  voiceInterim?: boolean;
  voiceLevel: number;
  justCompleted?: boolean;
  safety: SafetyState | null;
  hudStyle: HudStyle;
  hudTheme: HudTheme;
  hudMark: HudMark;
  needsAiSetup?: boolean;
}

const DRAG_THRESHOLD_PX = 5;

export function CommandPill({
  mode,
  onModeChange,
  provider,
  voiceBackendLabel,
  promptInputRef,
  prompt,
  onPromptChange,
  onSubmit,
  onStop,
  onToggleVoice,
  onOpenSettings,
  onResetSafety,
  studioOpen,
  onToggleStudio,
  onCollapseToPuck,
  menuOpen,
  onToggleMenu,
  onCloseMenu,
  isBusy,
  stepStatus,
  voiceLive,
  voiceInterim = false,
  voiceLevel,
  justCompleted = false,
  safety,
  hudStyle,
  hudTheme,
  hudMark,
  needsAiSetup = false,
}: CommandPillProps) {
  const iconDraggedRef = useRef(false);

  // Keep the latest live-dictated words scrolled smoothly into view inside the bar
  useEffect(() => {
    const el = promptInputRef?.current;
    if (el && voiceLive && prompt) {
      el.scrollLeft = el.scrollWidth;
    }
  }, [prompt, promptInputRef, voiceLive]);

  const handleSubmit = (e: FormEvent) => {
    e.preventDefault();
    if (!prompt.trim() || isBusy) return;
    onCloseMenu();
    onSubmit();
  };

  const handleInputKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Escape") {
      if (menuOpen) {
        e.preventDefault();
        onCloseMenu();
        return;
      }
      if (!isBusy && !studioOpen) {
        e.preventDefault();
        onCollapseToPuck();
      }
    }
  };

  // Click (< 5px) on the bar's left icon immediately shrinks to floating icon; drag (>= 5px) moves the bar
  const handleIconPointerDown = (e: ReactPointerEvent<HTMLButtonElement>) => {
    if (e.button !== 0 || studioOpen) return;
    iconDraggedRef.current = false;
    const startX = e.screenX;
    const startY = e.screenY;

    const cleanup = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onUp);
    };

    const onMove = (mv: PointerEvent) => {
      if (Math.hypot(mv.screenX - startX, mv.screenY - startY) >= DRAG_THRESHOLD_PX) {
        iconDraggedRef.current = true;
        cleanup();
        if (overfly.isTauriRuntime()) {
          void getCurrentWindow().startDragging().catch(() => {});
        }
      }
    };

    const onUp = () => {
      cleanup();
    };

    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onUp);
  };

  const handleIconClick = () => {
    if (iconDraggedRef.current) {
      iconDraggedRef.current = false;
      return;
    }
    if (!studioOpen) {
      onCollapseToPuck();
    }
  };

  const stopped = Boolean(safety?.emergency_stopped || safety?.human_paused);
  const hasPrompt = prompt.trim().length > 0;
  const companionMood: CompanionMood = stopped
    ? "stopped"
    : voiceLive
      ? "listening"
      : isBusy
        ? "acting"
        : justCompleted
          ? "done"
          : "idle";

  const toggleMode = () => onModeChange(mode === "act" ? "guide" : "act");

  return (
    <header className="command-bar">
      {studioOpen ? (
        <div className="brand-cluster drag-handle" data-tauri-drag-region>
          <span
            className={`brand-mark-wrap ${
              stopped ? "mark-stop" : isBusy ? "mark-act" : voiceLive ? "mark-live" : ""
            }`}
            data-tauri-drag-region
          >
            {hudStyle === "companion" ? (
              <MiniCompanionFace size={20} mood={companionMood} />
            ) : (
              <OverflyMark variant={hudMark} size={19} acting={isBusy} />
            )}
          </span>
          <span className="brand-name" data-tauri-drag-region>
            {hudTheme === "nothing" ? "OVERFLY" : "Overfly"}
          </span>
        </div>
      ) : (
        <button
          type="button"
          className={`brand-icon-btn ${
            stopped ? "mark-stop" : isBusy ? "mark-act" : voiceLive ? "mark-live" : ""
          }`}
          onPointerDown={handleIconPointerDown}
          onClick={handleIconClick}
          title="Click to shrink to icon · Drag to move"
          aria-label="Shrink to floating icon or drag to move"
        >
          {hudStyle === "companion" ? (
            <MiniCompanionFace size={20} mood={companionMood} />
          ) : (
            <OverflyMark variant={hudMark} size={19} acting={isBusy} />
          )}
        </button>
      )}

      <form className="prompt-form" onSubmit={handleSubmit}>
        {isBusy && !studioOpen ? (
          <div className="inline-step-readout" data-tauri-drag-region>
            <span className="step-pulse" aria-hidden="true" />
            <span className="inline-step-text">{stepStatus || "Working..."}</span>
          </div>
        ) : (
          <div className={`prompt-input-wrap ${voiceLive ? "is-voice-live" : ""}`}>
            {voiceLive && <span className="voice-writing-dot" aria-hidden="true" />}
            <input
              ref={promptInputRef}
              type="text"
              className={`prompt-input ${voiceLive && voiceInterim ? "is-voice-interim" : ""}`}
              value={prompt}
              onChange={(e) => onPromptChange(e.target.value)}
              onKeyDown={handleInputKeyDown}
              placeholder={
                voiceLive
                  ? stepStatus || `Listening (${voiceBackendLabel})...`
                  : needsAiSetup
                    ? "Connect Ollama or paste any API key in Settings..."
                    : mode === "guide"
                      ? "Ask where something is..."
                      : hudTheme === "nothing"
                        ? "ENTER COMMAND_"
                        : "Ask Overfly..."
              }
              disabled={isBusy}
              aria-label="Task instruction"
            />
          </div>
        )}

        <button
          type="button"
          className={`mode-pill-toggle ${mode === "act" ? "is-act" : "is-guide"}`}
          onClick={toggleMode}
          title={
            mode === "act"
              ? "Act mode — clicks & operates apps (click to switch to Guide)"
              : "Guide mode — highlights on screen only (click to switch to Act)"
          }
        >
          <span className="mode-pill-dot" aria-hidden="true" />
          <span>{hudTheme === "nothing" ? mode.toUpperCase() : mode === "act" ? "Act" : "Guide"}</span>
        </button>

        <button
          type="button"
          className={`voice-orb ${voiceLive ? "voice-live" : ""}`}
          onClick={onToggleVoice}
          title={
            voiceLive
              ? `Stop voice (${voiceBackendLabel}) — Alt+Shift+Space`
              : `Voice (${voiceBackendLabel}) — Alt+Shift+Space`
          }
          aria-label={voiceLive ? "Stop voice" : "Start voice"}
        >
          {voiceLive ? (
            <span className="voice-wave" aria-hidden="true">
              {[0.55, 0.9, 1.0, 0.85, 0.5].map((weight, i) => {
                const scale = Math.max(0.24, Math.min(1, 0.26 + voiceLevel * 0.9 * weight));
                return (
                  <span
                    key={i}
                    className="voice-wave-bar"
                    style={{ transform: `scaleY(${scale.toFixed(2)})` }}
                  />
                );
              })}
            </span>
          ) : (
            <Mic size={14} />
          )}
        </button>

        {stopped ? (
          <button
            type="button"
            className="btn-reset-inline"
            onClick={onResetSafety}
            title="Clear safety stop and resume"
          >
            <ShieldOff size={12} aria-hidden="true" />
            <span>Reset</span>
          </button>
        ) : isBusy ? (
          <button type="button" className="btn-stop" onClick={onStop} title="Stop action (Esc)">
            <Square size={10} aria-hidden="true" />
            <span>Esc</span>
          </button>
        ) : hasPrompt && !voiceLive ? (
          <button type="submit" className="btn-run-compact" title="Run command (Enter)" aria-label="Run command">
            <CornerDownLeft size={13} aria-hidden="true" />
          </button>
        ) : needsAiSetup && !voiceLive ? (
          <button
            type="button"
            className="tool-chip"
            onClick={onOpenSettings}
            title="Connect free local Ollama or paste any API key"
          >
            Connect AI
          </button>
        ) : null}
      </form>

      <div className="bar-right">
        {studioOpen ? (
          <>
            <button
              type="button"
              className="icon-btn"
              onClick={onToggleStudio}
              aria-label="Collapse to floating bar"
              title="Back to Floating HUD (Ctrl+I)"
            >
              <PanelBottomClose size={15} aria-hidden="true" />
            </button>
            <button
              type="button"
              className="icon-btn"
              onClick={onOpenSettings}
              aria-label="Open settings"
              title={`Settings · ${provider}`}
            >
              <Settings size={15} aria-hidden="true" />
            </button>
          </>
        ) : (
          <button
            type="button"
            className={`icon-btn ${menuOpen ? "is-active" : ""}`}
            onClick={onToggleMenu}
            aria-label="More options (Settings, Inspector, Quit)"
            aria-expanded={menuOpen}
            title="Settings, Inspector & Quit"
          >
            <MoreHorizontal size={15} aria-hidden="true" />
          </button>
        )}
      </div>
    </header>
  );
}

interface BarOverflowMenuProps {
  onOpenSettings: () => void;
  onOpenInspector: () => void;
  onQuit: () => void;
}

export function BarOverflowMenu({
  onOpenSettings,
  onOpenInspector,
  onQuit,
}: BarOverflowMenuProps) {
  return (
    <div className="bar-overflow-menu" role="menu" aria-label="Overfly options">
      <button type="button" className="bar-menu-item" role="menuitem" onClick={onOpenSettings}>
        <span>Settings &amp; Themes</span>
        <kbd>Ctrl+,</kbd>
      </button>
      <button type="button" className="bar-menu-item" role="menuitem" onClick={onOpenInspector}>
        <span>Inspector &amp; Log</span>
        <kbd>Ctrl+I</kbd>
      </button>
      <div className="bar-menu-sep" role="separator" />
      <button type="button" className="bar-menu-item is-danger" role="menuitem" onClick={onQuit}>
        <span>Quit Overfly</span>
        <kbd>Alt+F4</kbd>
      </button>
    </div>
  );
}
