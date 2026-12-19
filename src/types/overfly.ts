export type AgentMode = "guide" | "act";

export type HudLayout =
  | "puck"
  | "puck_active"
  | "pill"
  | "pill_ticker"
  | "pill_menu"
  | "pill_dialog"
  | "studio";

export type HudStyle = "puck" | "companion" | "bar";
export type HudTheme = "raycast" | "spotlight" | "fluent" | "nothing";
export type HudMark = "swift-horizon" | "line-swift" | "horizon-o" | "orbital-swift";
export type HudDock = "bottom_center" | "bottom_right" | "top_center";

export type ProviderId = "gemini" | "openai" | "anthropic" | "ollama" | "custom";

export interface WindowRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface WindowInfo {
  hwnd: number;
  pid: number;
  exe_name: string;
  title: string;
  rect: WindowRect;
  dpi: number;
  is_minimized: boolean;
  is_foreground: boolean;
  blocked_reason: string | null;
}

export interface CapturedFrame {
  id: string;
  hwnd: number | null;
  data_url: string;
  width: number;
  height: number;
  origin_x: number;
  origin_y: number;
  logical_width: number;
  logical_height: number;
  capture_method: string;
  frame_hash: string;
  changed: boolean;
  capture_ms: number;
}

export interface UiElement {
  index: number;
  control_type: string;
  name: string;
  value: string | null;
  automation_id: string | null;
  rect: WindowRect;
  rel_x: number;
  rel_y: number;
  is_enabled: boolean;
  is_focused: boolean;
  actions: string[];
}

export interface UiTreeSnapshot {
  hwnd: number;
  elements: UiElement[];
  formatted_tree: string;
  diff_summary: string | null;
  focused_element: string | null;
  capture_ms: number;
}

export interface OverlayBox {
  x: number;
  y: number;
  width: number;
  height: number;
  label?: string;
  color?: string;
}

export type OverlayShape =
  | {
      type: "box";
      x: number;
      y: number;
      width: number;
      height: number;
      label?: string;
      color?: string;
    }
  | {
      type: "circle";
      x: number;
      y: number;
      radius: number;
      label?: string;
      color?: string;
    }
  | {
      type: "arrow";
      from_x: number;
      from_y: number;
      to_x: number;
      to_y: number;
      label?: string;
      color?: string;
    }
  | {
      type: "label";
      x: number;
      y: number;
      text: string;
      color?: string;
    };

export interface SafetyState {
  emergency_stopped: boolean;
  human_paused: boolean;
  turn_active: boolean;
  desktop_locked: boolean;
  hooks_installed: boolean;
  self_pid: number;
}

export interface ActionLogEntry {
  id: string;
  timestamp: string;
  kind: "user" | "assistant" | "tool" | "overlay" | "safety" | "error";
  title: string;
  detail?: string;
  latencyMs?: number;
  mode?: AgentMode;
}

export interface PendingConfirmation {
  id: string;
  riskTier: "always-confirm" | "pre-approval";
  toolName: string;
  summary: string;
  reason: string;
  argsPreview: string;
}

export interface PointElementInfo {
  control_type: string;
  name: string;
  automation_id: string | null;
  rect: WindowRect;
  hwnd: number;
  exe_name: string;
  window_title: string;
  blocked_reason: string | null;
}

export interface ObservedTarget {
  frame: CapturedFrame;
  som_data_url: string | null;
  som_count: number;
  active_window: WindowInfo | null;
  ui_tree: UiTreeSnapshot | null;
}

export interface ActionBaseline {
  hwnd: number;
  title: string;
  roi_x: number;
  roi_y: number;
  roi_hash: number;
  focused_element: string | null;
}

export interface ActionVerification {
  verdict: "confirmed" | "no_visible_change";
  signals: string[];
  settle_ms: number;
  active_window_title: string | null;
}

export type SessionStateKind = "idle" | "guiding" | "acting" | "reviewing" | "paused" | "stopped";

export interface SessionSnapshot {
  state: SessionStateKind;
  generation_id: number;
  observation_id: number;
  scene_revision: number;
  active_review_id: string | null;
  last_reason: string | null;
  emergency_stopped: boolean;
  human_paused: boolean;
  hooks_installed: boolean;
  desktop_locked: boolean;
}

export interface NativeReviewResult {
  review_id: string;
  approved: boolean;
  outcome: "approved" | "cancelled" | "stopped" | "timed_out" | "drifted";
  reason: string | null;
}
