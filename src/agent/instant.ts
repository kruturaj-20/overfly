import * as overfly from "../bridge/tauriOverfly";
import type { AgentMode, WindowInfo } from "../types/overfly";

const BROWSER_EXES = new Set([
  "chrome.exe",
  "msedge.exe",
  "firefox.exe",
  "brave.exe",
  "opera.exe",
  "vivaldi.exe",
  "arc.exe",
  "chromium.exe",
]);

function isBrowserWindow(win: WindowInfo | null): boolean {
  if (!win) return false;
  if (BROWSER_EXES.has(win.exe_name.toLowerCase())) return true;
  const t = win.title.toLowerCase();
  return (
    t.endsWith(" - google chrome") ||
    t.endsWith(" - microsoft edge") ||
    t.endsWith(" — mozilla firefox") ||
    t.endsWith(" - brave")
  );
}

export interface InstantCommandResult {
  handled: boolean;
  summary?: string;
  latencyMs?: number;
}

function stripConversationalPrefix(raw: string): string {
  let s = raw.trim().replace(/[.!?]+$/, "").trim();
  const prefixRe =
    /^(?:hey\s+overfly[,:\s]+|overfly[,:\s]+|ok(?:ay)?[,:\s]+|please[,:\s]+|pls[,:\s]+|plz[,:\s]+|can\s+(?:you|u)\s+(?:please\s+|pls\s+)?|could\s+(?:you|u)\s+(?:please\s+|pls\s+)?|would\s+(?:you|u)\s+(?:please\s+|pls\s+)?|just\s+|go\s+ahead\s+and\s+)/i;
  for (let i = 0; i < 3; i++) {
    const next = s.replace(prefixRe, "").trim();
    if (next === s) break;
    s = next;
  }
  // Strip harmless trailing polite suffixes/commas emitted by Whisper (e.g. "Open Notepad, please.")
  s = s.replace(/(?:,\s*|\s+)(?:please|pls|plz|now|for\s+me|thanks|thank\s+you)[.!?]*$/i, "").trim();
  return s.replace(/[.!?,]+$/, "").trim();
}

function cleanAppTarget(raw: string): string {
  return raw
    .trim()
    .replace(/^(?:the|a|an|my)\s+/i, "")
    .replace(/\s+(?:app|application|browser|please|pls|now)$/i, "")
    .replace(/[.!?]+$/, "")
    .trim();
}

/**
 * Executes unambiguous, single-step local commands in <25ms with zero LLM round-trip
 * (handles natural phrasing like "can u open the chrome ?" and
 * "can u open the chrome and search for the best headphone").
 */
export async function tryInstantCommand(
  rawPrompt: string,
  mode: AgentMode,
  selectedWindow: WindowInfo | null,
): Promise<InstantCommandResult> {
  const trimmed = rawPrompt.trim();
  if (!trimmed || trimmed.length > 140) return { handled: false };

  const cleaned = stripConversationalPrefix(trimmed);
  const lower = cleaned.toLowerCase();
  const phrase = lower.replace(/\s+/g, " ").trim();
  const t0 = performance.now();

  // Always allowed in both Guide & Act modes
  if (
    phrase === "clear" ||
    phrase === "clear screen" ||
    phrase === "clear overlay" ||
    phrase === "clear annotations" ||
    phrase === "clear hud"
  ) {
    if (overfly.isTauriRuntime()) {
      await overfly.clearOverlay();
    }
    return {
      handled: true,
      summary: "Cleared on-screen annotations (instant local command)",
      latencyMs: Math.round(performance.now() - t0),
    };
  }

  // Remaining instant commands act on the desktop -> Act mode only
  if (mode !== "act" || !overfly.isTauriRuntime()) {
    return { handled: false };
  }

  // 1. Direct browser + web search fast-path:
  //    e.g. "can u open the chrome and search for the best headphone"
  //         "open youtube and search for lo-fi beats"
  //         "google best wireless headphones"
  const browserSearchMatch =
    /^(?:open|launch)\s+(?:the\s+)?(chrome|google chrome|edge|microsoft edge|brave|firefox|browser)(?:,\s*|\s+)and\s+(?:search(?:\s+google)?(?:\s+for)?|google|look\s+up|find)\s+(.+)$/i.exec(
      cleaned,
    );
  if (browserSearchMatch) {
    const rawBrowser = browserSearchMatch[1].toLowerCase();
    const query = browserSearchMatch[2].trim();
    if (query && !/[;,]/.test(query) && !/\s+and\s+/i.test(query)) {
      const browser = rawBrowser === "browser" ? undefined : rawBrowser;
      const url = `https://www.google.com/search?q=${encodeURIComponent(query)}`;
      const msg = await overfly.openUrl(url, browser);
      return {
        handled: true,
        summary: `${msg} — searched "${query}" (instant)`,
        latencyMs: Math.round(performance.now() - t0),
      };
    }
  }

  const ytSearchMatch =
    /^(?:(?:open|launch)\s+(?:the\s+)?youtube(?:,\s*|\s+)and\s+search(?:\s+for)?|search\s+youtube\s+(?:for\s+)?)(.+)$/i.exec(
      cleaned,
    );
  if (ytSearchMatch) {
    const query = ytSearchMatch[1].trim();
    if (query && !/[;,]/.test(query) && !/\s+and\s+/i.test(query)) {
      const url = `https://www.youtube.com/results?search_query=${encodeURIComponent(query)}`;
      const msg = await overfly.openUrl(url);
      return {
        handled: true,
        summary: `${msg} — YouTube search "${query}" (instant)`,
        latencyMs: Math.round(performance.now() - t0),
      };
    }
  }

  const directSearchMatch =
    /^(?:google|search\s+(?:google\s+)?for|search\s+the\s+web\s+for)\s+(.+)$/i.exec(cleaned);
  if (directSearchMatch) {
    const query = directSearchMatch[1].trim();
    if (query && !/[;,]/.test(query) && !/\s+and\s+/i.test(query)) {
      const url = `https://www.google.com/search?q=${encodeURIComponent(query)}`;
      const msg = await overfly.openUrl(url);
      return {
        handled: true,
        summary: `${msg} — searched "${query}" (instant)`,
        latencyMs: Math.round(performance.now() - t0),
      };
    }
  }

  // Compound multi-step commands go to the full AI agent loop
  if ([" and ", " then ", ";", ","].some((c) => lower.includes(c))) {
    return { handled: false };
  }

  // 2. Direct http(s) URL opening or Windows app launching (<20ms, zero LLM RTT)
  if (lower.startsWith("open ") || lower.startsWith("launch ") || lower.startsWith("start ")) {
    const rawTarget = cleaned.slice(cleaned.indexOf(" ") + 1).trim();
    if (/^https?:\/\/[^\s]+$/i.test(rawTarget)) {
      const msg = await overfly.openUrl(rawTarget);
      return {
        handled: true,
        summary: `${msg} (instant local command)`,
        latencyMs: Math.round(performance.now() - t0),
      };
    }
    const safeInstantApps: Record<string, string> = {
      notepad: "notepad",
      calculator: "calc",
      calc: "calc",
      paint: "mspaint",
      chrome: "chrome",
      "google chrome": "chrome",
      edge: "msedge",
      "microsoft edge": "msedge",
      explorer: "explorer",
      "file explorer": "explorer",
      files: "explorer",
      vscode: "code",
      "vs code": "code",
      "visual studio code": "code",
    };
    const appKey = cleanAppTarget(rawTarget).toLowerCase();
    if (safeInstantApps[appKey]) {
      const msg = await overfly.launchApp(safeInstantApps[appKey]);
      return {
        handled: true,
        summary: `${msg} (instant local command)`,
        latencyMs: Math.round(performance.now() - t0),
      };
    }
    // Also match ANY indexed Windows Start Menu app (e.g. "open spotify", "open word", "open discord")
    if (appKey.length >= 2 && appKey.split(/\s+/).length <= 3) {
      try {
        const installed = await overfly.listInstalledApps();
        const match = installed.find((a) => {
          const n = a.name.toLowerCase();
          return n === appKey || n.startsWith(`${appKey} `) || n === `${appKey}.exe`;
        });
        if (match) {
          const msg = await overfly.launchApp(match.name);
          return {
            handled: true,
            summary: `${msg} (instant Start Menu launch)`,
            latencyMs: Math.round(performance.now() - t0),
          };
        }
      } catch {
        // Fall through to LLM if index unavailable
      }
    }
  }

  // Instant scroll commands
  const scrollNotches = parseScrollNotches(phrase);
  if (scrollNotches !== null) {
    const fg = selectedWindow ?? (await overfly.getForegroundWindow());
    if (fg && !fg.blocked_reason) {
      await overfly.activateWindow(fg.hwnd);
    }
    const cx = fg ? Math.round(fg.rect.x + fg.rect.width * 0.5) : 640;
    const cy = fg ? Math.round(fg.rect.y + fg.rect.height * 0.5) : 400;
    await overfly.scrollAt({
      x: cx,
      y: cy,
      deltaX: 0,
      deltaY: scrollNotches * 120,
      relativeToWindow: false,
    });
    return {
      handled: true,
      summary: `Scrolled ${scrollNotches > 0 ? "down" : "up"} ${Math.abs(scrollNotches)} notch(es) on ${fg?.exe_name ?? "desktop"} (instant)`,
      latencyMs: Math.round(performance.now() - t0),
    };
  }

  // Browser tab switching
  if (phrase === "next tab" || phrase === "previous tab" || phrase === "prev tab") {
    const fg = selectedWindow ?? (await overfly.getForegroundWindow());
    if (fg && isBrowserWindow(fg)) {
      const chord = phrase === "next tab" ? "Ctrl+Tab" : "Ctrl+Shift+Tab";
      await overfly.activateWindow(fg.hwnd);
      await overfly.pressKey(chord, fg.hwnd);
      return {
        handled: true,
        summary: `Switched ${fg.exe_name} tab via ${chord} (instant)`,
        latencyMs: Math.round(performance.now() - t0),
      };
    }
  }

  return { handled: false };
}

function parseScrollNotches(phrase: string): number | null {
  if (phrase === "scroll down") return 3;
  if (phrase === "scroll up") return -3;
  if (phrase === "page down") return 8;
  if (phrase === "page up") return -8;
  const match = /^scroll (up|down) (\d+)$/.exec(phrase);
  if (!match) return null;
  const count = Math.min(20, Math.max(0, Number(match[2])));
  if (count === 0) return null;
  return match[1] === "down" ? count : -count;
}
