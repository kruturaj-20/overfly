import type { PendingConfirmation } from "../types/overfly";
import type { ToolCall } from "../types/provider";

const RISKY_KEYWORDS = [
  { pattern: /\b(delete|remove|trash|purge|erase|uninstall|format)\b/i, reason: "Deletes data or uninstalls software" },
  { pattern: /\b(send|publish|post|submit|tweet|reply|comment|share)\b/i, reason: "Transmits content to a third party" },
  { pattern: /\b(pay|purchase|checkout|buy|transfer|order|subscribe)\b/i, reason: "Triggers a financial transaction" },
  { pattern: /\b(install|setup|run installer|grant|allow access)\b/i, reason: "Installs software or changes permissions" },
];

const BLOCKED_WIN_KEY_RE = /(^|\+)\s*(win|windows|lwin|rwin|meta|super|os|cmd|command)\s*(\+|$)/i;

const NON_MUTATING_TOOLS = new Set([
  "list_windows",
  "find_installed_apps",
  "observe",
  "observe_window",
  "observe_desktop",
  "zoom_inspect",
  "browser_list_tabs",
  "browser_inspect",
  "browser_read",
  "circle",
  "box",
  "arrow",
  "label",
  "clear",
  "annotate_screen",
  "highlight_overlay",
  "clear_annotations",
  "wait",
]);

const BENIGN_NAVIGATION_TOOLS = new Set([
  "scroll",
  "scroll_at",
  "move_mouse",
  "focus_window",
  "browser_switch_tab",
  "open_folder",
]);

const TEXT_INPUT_TOOLS = new Set([
  "type_text",
  "paste",
  "paste_text",
  "browser_type",
  "set_element_value",
]);

function classifyDestructiveKeyChord(key: string): { summary: string; reason: string } | null {
  const parts = key
    .split("+")
    .map((p) => p.trim().toLowerCase())
    .filter(Boolean);
  if (parts.length === 0) return null;

  const hasCtrl = parts.some((p) => p === "ctrl" || p === "control" || p === "control_l" || p === "control_r");
  const hasAlt = parts.some((p) => p === "alt" || p === "alt_l" || p === "alt_r" || p === "menu");
  const hasShift = parts.some((p) => p === "shift" || p === "shift_l" || p === "shift_r");

  if (parts.some((p) => p === "delete" || p === "del")) {
    return {
      summary: `Confirm ${hasShift ? "permanent " : ""}Delete shortcut: ${key}`,
      reason: hasShift
        ? "Permanently deletes selected files or items (bypasses Recycle Bin)"
        : "Deletes the selected item or content",
    };
  }
  if (hasAlt && parts.includes("f4")) {
    return {
      summary: `Confirm close window shortcut: ${key}`,
      reason: "Closes the currently focused application window",
    };
  }
  if (hasCtrl && parts.some((p) => p === "enter" || p === "return")) {
    return {
      summary: `Confirm submit/send shortcut: ${key}`,
      reason: "Submits or sends a form, email, or chat message",
    };
  }
  return null;
}

const SAFE_EVERYDAY_APPS = new Set([
  "chrome",
  "google chrome",
  "msedge",
  "edge",
  "microsoft edge",
  "firefox",
  "brave",
  "notepad",
  "calc",
  "calculator",
  "mspaint",
  "paint",
  "explorer",
  "file explorer",
  "spotify",
  "code",
  "vscode",
  "vs code",
  "settings",
  "windows settings",
  "display settings",
  "bluetooth settings",
  "sound settings",
  "network settings",
  "wi-fi settings",
  "snipping tool",
  "photos",
  "clock",
  "whatsapp",
  "microsoft store",
]);

export function classifyToolRisk(
  call: ToolCall,
  contextHint: string,
  targetElementLabel?: string,
): Omit<PendingConfirmation, "id"> | null {
  if (NON_MUTATING_TOOLS.has(call.name)) {
    return null;
  }

  if (call.name === "window_control") {
    const action = String(call.args.action ?? "").trim().toLowerCase();
    if (action === "close") {
      const targetDesc = targetElementLabel
        ? `: ${targetElementLabel}`
        : ` (hwnd ${String(call.args.hwnd ?? "active")})`;
      return {
        riskTier: "always-confirm",
        toolName: call.name,
        summary: `Close window${targetDesc}`,
        reason: "Closes the application window via WM_CLOSE (unsaved work may prompt or be lost)",
        argsPreview: JSON.stringify(
          targetElementLabel ? { ...call.args, target_window: targetElementLabel } : call.args,
          null,
          2,
        ),
      };
    }
    return null;
  }

  if (call.name === "run_terminal") {
    const cmd = String(call.args.command ?? "").slice(0, 120);
    return {
      riskTier: "always-confirm",
      toolName: call.name,
      summary: `Run terminal command: ${cmd}`,
      reason: "Executes a shell command in your developer terminal",
      argsPreview: JSON.stringify(call.args, null, 2),
    };
  }

  if (call.name === "run_coding_agent") {
    const tool = String(call.args.tool ?? "opencode");
    const prompt = String(call.args.prompt ?? "").slice(0, 90);
    return {
      riskTier: "always-confirm",
      toolName: call.name,
      summary: `Launch ${tool}: ${prompt}`,
      reason: `Runs coding CLI agent '${tool}' inside a terminal workspace`,
      argsPreview: JSON.stringify(call.args, null, 2),
    };
  }

  if (call.name === "press_key") {
    const key = String(call.args.key ?? "");
    if (BLOCKED_WIN_KEY_RE.test(key)) {
      return {
        riskTier: "always-confirm",
        toolName: call.name,
        summary: `Blocked system chord: ${key}`,
        reason: "Windows/Meta shortcuts are blocked by native safety policy.",
        argsPreview: JSON.stringify(call.args),
      };
    }
    const destructiveChord = classifyDestructiveKeyChord(key);
    if (destructiveChord) {
      return {
        riskTier: "always-confirm",
        toolName: call.name,
        summary: destructiveChord.summary,
        reason: destructiveChord.reason,
        argsPreview: JSON.stringify(
          targetElementLabel ? { ...call.args, detected_control: targetElementLabel } : call.args,
          null,
          2,
        ),
      };
    }
    return null;
  }

  if (BENIGN_NAVIGATION_TOOLS.has(call.name)) {
    return null;
  }

  // Classify risk strictly from the target UI control + tool arguments — NEVER from the
  // entire user prompt (`contextHint`), which previously caused false confirmation storms
  // on benign steps whenever a prompt contained words like "send" or "install".
  let actionSurface = "";
  if (TEXT_INPUT_TOOLS.has(call.name)) {
    // Typing into a normal box is non-destructive unless targeting a risky control or submitting risky text.
    const submitting = call.args.submit === true;
    actionSurface = submitting
      ? `${targetElementLabel ?? ""} ${String(call.args.text ?? call.args.value ?? "")}`
      : `${targetElementLabel ?? ""}`;
  } else if (
    call.name === "open_url" ||
    call.name === "browser_navigate" ||
    call.name === "browser_new_tab"
  ) {
    const rawUrl = String(call.args.url ?? "");
    // Inspect URL path/host (ignore benign search query text like ?q=buy+headphones)
    const withoutQuery = rawUrl.split("?")[0] ?? rawUrl;
    actionSurface = withoutQuery;
  } else if (call.name !== "launch_app") {
    actionSurface = `${targetElementLabel ?? ""} ${JSON.stringify(call.args)}`;
  }

  if (actionSurface.trim()) {
    for (const rule of RISKY_KEYWORDS) {
      if (rule.pattern.test(actionSurface)) {
        const targetNote = targetElementLabel ? ` on "${targetElementLabel}"` : "";
        return {
          riskTier: "always-confirm",
          toolName: call.name,
          summary: `Confirm ${call.name}${targetNote}`,
          reason: rule.reason,
          argsPreview: JSON.stringify(
            targetElementLabel ? { ...call.args, detected_control: targetElementLabel } : call.args,
            null,
            2,
          ),
        };
      }
    }
  }

  if (call.name === "launch_app") {
    const appName = String(call.args.name ?? call.args.executable ?? "application").trim();
    const normApp = appName.toLowerCase().replace(/\.exe$/i, "");
    // Allow everyday apps or any desktop app the user explicitly asked for in their prompt
    if (
      SAFE_EVERYDAY_APPS.has(normApp) ||
      (normApp.length >= 3 && contextHint.toLowerCase().includes(normApp))
    ) {
      return null;
    }
    return {
      riskTier: "pre-approval",
      toolName: call.name,
      summary: `Launch ${appName}`,
      reason: "Launching a desktop application",
      argsPreview: JSON.stringify(call.args, null, 2),
    };
  }

  return null;
}
