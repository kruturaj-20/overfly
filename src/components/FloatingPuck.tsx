import { getCurrentWindow } from "@tauri-apps/api/window";
import { Maximize2, Mic, Square } from "lucide-react";
import { useRef, useState, type MouseEvent, type PointerEvent as ReactPointerEvent } from "react";
import * as overfly from "../bridge/tauriOverfly";
import type { HudMark, HudStyle, HudTheme, SafetyState } from "../types/overfly";
import { MiniCompanionFace, OverflyMark, type CompanionMood } from "./OverflyMark";

interface FloatingPuckProps {
  hudStyle: HudStyle;
  hudTheme: HudTheme;
  hudMark: HudMark;
  isBusy: boolean;
  voiceLive: boolean;
  voiceLevel: number;
  justCompleted: boolean;
  stepStatus: string | null;
  safety: SafetyState | null;
  onExpand: () => void;
  onStop: () => void;
  onToggleVoice: () => void;
  onResetSafety: () => void;
}

const DRAG_THRESHOLD_PX = 5;

export function FloatingPuck({
  hudStyle,
  hudTheme,
  hudMark,
  isBusy,
  voiceLive,
  voiceLevel,
  justCompleted,
  stepStatus,
  safety,
  onExpand,
  onStop,
  onToggleVoice,
  onResetSafety,
}: FloatingPuckProps) {
  const [gaze, setGaze] = useState<{ x: number; y: number }>({ x: 0, y: 0 });
  const didDragRef = useRef(false);
  const stopped = Boolean(safety?.emergency_stopped || safety?.human_paused);
  const active = isBusy || voiceLive || stopped;
  const isCompanion = hudStyle === "companion";

  const mood: CompanionMood = stopped
    ? "stopped"
    : voiceLive
      ? "listening"
      : isBusy
        ? "acting"
        : justCompleted
          ? "done"
          : "idle";

  const beginDragOrClick = (e: ReactPointerEvent<HTMLElement>) => {
    if (e.button !== 0) return;
    didDragRef.current = false;
    const startX = e.screenX;
    const startY = e.screenY;

    const cleanup = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onUp);
    };

    const onMove = (mv: PointerEvent) => {
      if (Math.hypot(mv.screenX - startX, mv.screenY - startY) >= DRAG_THRESHOLD_PX) {
        didDragRef.current = true;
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

  const handleExpandClick = () => {
    if (didDragRef.current) {
      didDragRef.current = false;
      return;
    }
    onExpand();
  };

  const handleMouseMove = (e: MouseEvent<HTMLButtonElement>) => {
    if (!isCompanion) return;
    const r = e.currentTarget.getBoundingClientRect();
    const dx = (e.clientX - (r.left + r.width / 2)) / (r.width / 2);
    const dy = (e.clientY - (r.top + r.height / 2)) / (r.height / 2);
    setGaze({
      x: Math.max(-2.4, Math.min(2.4, dx * 2.4)),
      y: Math.max(-1.8, Math.min(1.8, dy * 1.8)),
    });
  };

  // Active live compact strip (326x52) — draggable & shows live step + instant Esc/Stop
  if (active) {
    const statusLabel = stopped
      ? safety?.emergency_stopped
        ? "Stopped (Esc) — click Reset"
        : "Paused — human takeover"
      : voiceLive
        ? stepStatus || "Listening..."
        : stepStatus || "Working...";

    return (
      <div className={`puck-active-strip ${isCompanion ? "is-companion" : ""}`} data-hud-theme={hudTheme}>
        <button
          type="button"
          className="puck-active-lead"
          onPointerDown={beginDragOrClick}
          onClick={handleExpandClick}
          title="Click to expand · Drag to move"
        >
          {isCompanion ? (
            <MiniCompanionFace size={22} mood={mood} />
          ) : (
            <OverflyMark variant={hudMark} size={20} acting={isBusy} />
          )}
          <span
            className={`puck-status-dot ${
              stopped ? "dot-stop" : voiceLive ? "dot-live" : "dot-act"
            }`}
            aria-hidden="true"
          />
          <span className="puck-active-label">{statusLabel}</span>
        </button>

        <div className="puck-active-actions">
          {voiceLive && (
            <button
              type="button"
              className="puck-mini-btn is-live"
              onClick={onToggleVoice}
              title="Stop voice (Alt+Shift+Space)"
              aria-label="Stop voice"
            >
              <span className="voice-wave" aria-hidden="true">
                {[0.55, 1.0, 0.7].map((w, i) => {
                  const s = Math.max(0.24, Math.min(1, 0.28 + voiceLevel * 0.9 * w));
                  return (
                    <span
                      key={i}
                      className="voice-wave-bar"
                      style={{ transform: `scaleY(${s.toFixed(2)})` }}
                    />
                  );
                })}
              </span>
            </button>
          )}

          {stopped ? (
            <button type="button" className="puck-kbd-btn" onClick={onResetSafety}>
              Reset
            </button>
          ) : isBusy ? (
            <button
              type="button"
              className="puck-kbd-btn is-stop"
              onClick={onStop}
              title="Stop action (Esc)"
            >
              <Square size={10} aria-hidden="true" />
              Esc
            </button>
          ) : !voiceLive ? (
            <button
              type="button"
              className="puck-mini-btn"
              onClick={onToggleVoice}
              title="Toggle voice"
              aria-label="Toggle voice"
            >
              <Mic size={13} aria-hidden="true" />
            </button>
          ) : null}

          <button
            type="button"
            className="puck-mini-btn"
            onClick={onExpand}
            title="Expand command bar (Alt+Space)"
            aria-label="Expand command bar"
          >
            <Maximize2 size={12} aria-hidden="true" />
          </button>
        </div>
      </div>
    );
  }

  // Idle compact 60x60 floating launcher — click to expand, drag (>= 5px) to move anywhere
  return (
    <div className="puck-stage" data-hud-theme={hudTheme}>
      <button
        type="button"
        className={`puck-launcher ${isCompanion ? "is-companion" : ""} ${justCompleted ? "is-done" : ""}`}
        onPointerDown={beginDragOrClick}
        onClick={handleExpandClick}
        onMouseMove={handleMouseMove}
        onMouseLeave={() => setGaze({ x: 0, y: 0 })}
        onContextMenu={(e) => {
          e.preventDefault();
          onToggleVoice();
        }}
        title="Click to open · Drag to move · Right-click for Voice"
        aria-label="Open Overfly command bar or drag to reposition"
      >
        {hudTheme === "nothing" && <span className="nothing-pin" aria-hidden="true" />}
        {isCompanion ? (
          <MiniCompanionFace size={34} mood={mood} gazeX={gaze.x} gazeY={gaze.y} />
        ) : (
          <OverflyMark variant={hudMark} size={32} />
        )}
      </button>
    </div>
  );
}
