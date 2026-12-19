const DEFAULT_SETTINGS = {
  enabled: true,
  trustedInput: true,
  port: 17373,
};

let activeSocket = null;
let connecting = false;
const attachedDebuggerTabs = new Set();

function normalizePort(raw) {
  const num = Math.trunc(Number(raw));
  if (Number.isInteger(num) && num >= 1024 && num <= 65535) {
    return num;
  }
  return DEFAULT_SETTINGS.port;
}

function isAllowedHttpUrl(raw) {
  const trimmed = String(raw ?? "").trim();
  if (!trimmed || /[\s\x00-\x1f\x7f]/.test(trimmed)) return false;
  try {
    const parsed = new URL(trimmed);
    return (parsed.protocol === "http:" || parsed.protocol === "https:") && Boolean(parsed.hostname);
  } catch {
    return false;
  }
}

function assertTabScriptable(tab) {
  const url = String(tab?.url || "");
  if (!isAllowedHttpUrl(url)) {
    throw new Error(
      `Blocked browser inspection/action on restricted URL "${url.slice(0, 80)}" — only http:// and https:// pages are allowed`,
    );
  }
}

async function detachDebuggerTab(tabId) {
  attachedDebuggerTabs.delete(tabId);
  try {
    await chrome.debugger.detach({ tabId });
  } catch {
    // Already detached or tab closed
  }
}

async function detachAllDebuggers() {
  const ids = Array.from(attachedDebuggerTabs);
  attachedDebuggerTabs.clear();
  await Promise.all(
    ids.map((tabId) => chrome.debugger.detach({ tabId }).catch(() => {})),
  );
}

chrome.tabs.onRemoved.addListener((tabId) => {
  if (attachedDebuggerTabs.has(tabId)) {
    void detachDebuggerTab(tabId);
  }
});

chrome.debugger.onDetach.addListener((source) => {
  if (source?.tabId !== undefined) {
    attachedDebuggerTabs.delete(source.tabId);
  }
});

async function getSettings() {
  const stored = await chrome.storage.local.get([
    "enabled",
    "trustedInput",
    "port",
    "connectionState",
    "lastAction",
    "lastError",
  ]);
  return {
    enabled: stored.enabled ?? DEFAULT_SETTINGS.enabled,
    trustedInput: stored.trustedInput ?? DEFAULT_SETTINGS.trustedInput,
    port: normalizePort(stored.port),
    connectionState: stored.connectionState ?? "disconnected",
    lastAction: stored.lastAction ?? "",
    lastError: stored.lastError ?? "",
  };
}

async function setState(patch) {
  await chrome.storage.local.set(patch);
  if (patch.connectionState) {
    await updateBadge(patch.connectionState);
  }
}

async function updateBadge(state) {
  if (state === "connected") {
    await chrome.action.setBadgeText({ text: "ON" });
    await chrome.action.setBadgeBackgroundColor({ color: "#10B981" });
  } else if (state === "disabled") {
    await chrome.action.setBadgeText({ text: "OFF" });
    await chrome.action.setBadgeBackgroundColor({ color: "#475569" });
  } else {
    await chrome.action.setBadgeText({ text: "" });
  }
}

async function resolveTargetTab(tabIdParam) {
  if (tabIdParam !== null && tabIdParam !== undefined && String(tabIdParam).trim() !== "") {
    const parsed = Number(tabIdParam);
    if (!Number.isFinite(parsed)) {
      throw new Error(`Invalid browser tab_id '${tabIdParam}'`);
    }
    try {
      return await chrome.tabs.get(parsed);
    } catch {
      throw new Error(`Browser tab '${tabIdParam}' not found — call browser_list_tabs to list open tabs`);
    }
  }
  const activeTabs = await chrome.tabs.query({ active: true, lastFocusedWindow: true });
  const webActive = activeTabs.find(
    (t) => t.url && (t.url.startsWith("http://") || t.url.startsWith("https://")),
  );
  if (webActive) return webActive;
  if (activeTabs[0]) return activeTabs[0];

  const allTabs = await chrome.tabs.query({});
  const anyWeb = allTabs.find(
    (t) => t.url && (t.url.startsWith("http://") || t.url.startsWith("https://")),
  );
  if (anyWeb) return anyWeb;
  if (allTabs[0]) return allTabs[0];
  throw new Error("No open browser tabs found");
}

// Runs inside the webpage with ZERO DOM attribute mutation (stores node refs on Symbol.for).
function pageInspectDom() {
  const INTERACTIVE =
    "a[href],button,input,textarea,select,[role='button'],[role='link'],[role='textbox'],[role='searchbox'],[role='tab'],[role='menuitem'],[contenteditable='true'],summary";
  const nodes = [];
  const elements = [];
  const seen = new Set();

  function walkRoot(root, offsetX, offsetY, depth) {
    if (!root || depth > 4 || elements.length >= 90) return;
    let list;
    try {
      list = root.querySelectorAll(INTERACTIVE);
    } catch {
      return;
    }
    for (const el of list) {
      if (elements.length >= 90) break;
      if (seen.has(el)) continue;
      seen.add(el);
      const r = el.getBoundingClientRect();
      if (r.width < 4 || r.height < 4) continue;
      if (r.bottom < 0 || r.top > window.innerHeight + 60) continue;
      const st = window.getComputedStyle(el);
      if (st.visibility === "hidden" || st.display === "none" || Number(st.opacity) === 0) continue;

      const label = (
        el.getAttribute("aria-label") ||
        el.innerText ||
        el.value ||
        el.getAttribute("placeholder") ||
        el.getAttribute("title") ||
        ""
      )
        .replace(/\s+/g, " ")
        .trim()
        .slice(0, 90);
      const tag = el.tagName.toLowerCase();
      if (!label && !["input", "textarea", "select"].includes(tag)) continue;

      const idx = nodes.length;
      nodes.push(el);
      elements.push({
        index: idx,
        tag,
        role: el.getAttribute("role") || el.getAttribute("type") || tag,
        text: label,
        placeholder: el.getAttribute("placeholder") || null,
        href: tag === "a" ? (el.href || "").slice(0, 140) || null : null,
        x: Math.round(r.left + offsetX + r.width / 2),
        y: Math.round(r.top + offsetY + r.height / 2),
        width: Math.round(r.width),
        height: Math.round(r.height),
      });
    }

    let all;
    try {
      all = root.querySelectorAll("*");
    } catch {
      return;
    }
    for (const host of all) {
      if (elements.length >= 90) break;
      if (host.shadowRoot) {
        walkRoot(host.shadowRoot, offsetX, offsetY, depth + 1);
      }
      if (host.tagName === "IFRAME") {
        try {
          const doc = host.contentDocument;
          if (doc) {
            const fr = host.getBoundingClientRect();
            walkRoot(doc, offsetX + fr.left, offsetY + fr.top, depth + 1);
          }
        } catch {
          // Cross-origin iframe safely skipped
        }
      }
    }
  }

  walkRoot(document, 0, 0, 0);
  window[Symbol.for("overfly.cdp.nodes")] = nodes;

  const textExcerpt = (document.body?.innerText || "")
    .replace(/\n{3,}/g, "\n\n")
    .trim()
    .slice(0, 2500);

  return {
    title: document.title || "",
    url: location.href || "",
    elements,
    text_excerpt: textExcerpt,
  };
}

function pageReadText() {
  return {
    title: document.title || "",
    url: location.href || "",
    text: (document.body?.innerText || "")
      .replace(/\n{3,}/g, "\n\n")
      .trim()
      .slice(0, 6000),
  };
}

function pageLocateNode(index, selectAll) {
  const nodes = window[Symbol.for("overfly.cdp.nodes")] || [];
  const el = nodes[index];
  if (!el || !el.isConnected) {
    return {
      ok: false,
      error: `Element [cdp:${index}] no longer exists. Run browser_inspect again.`,
    };
  }
  el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
  const r = el.getBoundingClientRect();
  if (selectAll) {
    el.focus();
    if (el.isContentEditable) {
      try {
        const range = document.createRange();
        range.selectNodeContents(el);
        const sel = window.getSelection();
        sel?.removeAllRanges();
        sel?.addRange(range);
      } catch {
        // Ignore selection errors
      }
    } else if (typeof el.select === "function") {
      try {
        el.select();
      } catch {
        // Not all input types support select()
      }
    }
  }
  return {
    ok: true,
    x: r.left + r.width / 2,
    y: r.top + r.height / 2,
    label: (
      el.getAttribute("aria-label") ||
      el.innerText ||
      el.getAttribute("placeholder") ||
      el.tagName
    )
      .trim()
      .slice(0, 60),
  };
}

function pageFallbackClick(index) {
  const nodes = window[Symbol.for("overfly.cdp.nodes")] || [];
  const el = nodes[index];
  if (!el || !el.isConnected) {
    return { ok: false, error: `Element [cdp:${index}] not found. Call browser_inspect first.` };
  }
  el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
  el.focus();
  el.click();
  return { ok: true, label: (el.innerText || el.getAttribute("aria-label") || el.tagName).trim().slice(0, 60) };
}

function pageFallbackType(index, text, submit, clear) {
  const nodes = window[Symbol.for("overfly.cdp.nodes")] || [];
  const el = nodes[index];
  if (!el || !el.isConnected) {
    return { ok: false, error: `Element [cdp:${index}] not found. Call browser_inspect first.` };
  }
  el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
  el.focus();
  const tag = el.tagName.toLowerCase();
  if (tag === "input" || tag === "textarea") {
    const nextVal = clear ? text : `${el.value || ""}${text}`;
    const proto = tag === "textarea" ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    const setter = Object.getOwnPropertyDescriptor(proto, "value")?.set;
    if (setter) setter.call(el, nextVal);
    else el.value = nextVal;
    el.dispatchEvent(new Event("input", { bubbles: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  } else if (el.isContentEditable) {
    el.textContent = clear ? text : `${el.textContent || ""}${text}`;
    el.dispatchEvent(new InputEvent("input", { bubbles: true, data: text, inputType: "insertText" }));
  }
  if (submit) {
    el.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", code: "Enter", keyCode: 13, bubbles: true }));
    el.dispatchEvent(new KeyboardEvent("keyup", { key: "Enter", code: "Enter", keyCode: 13, bubbles: true }));
    if (el.form && typeof el.form.requestSubmit === "function") {
      try {
        el.form.requestSubmit();
      } catch {
        // Ignore form submit errors
      }
    }
  }
  return { ok: true };
}

async function withDebugger(tabId, fn) {
  const target = { tabId };
  let attachedHere = false;
  try {
    await chrome.debugger.attach(target, "1.3");
    attachedHere = true;
    attachedDebuggerTabs.add(tabId);
  } catch (err) {
    const msg = String(err?.message || err);
    if (!msg.includes("Already attached")) {
      throw err;
    }
    attachedDebuggerTabs.add(tabId);
  }
  try {
    return await fn((method, params) => chrome.debugger.sendCommand(target, method, params));
  } finally {
    if (attachedHere || attachedDebuggerTabs.has(tabId)) {
      await detachDebuggerTab(tabId);
    }
  }
}

async function handleRpc(method, params) {
  const settings = await getSettings();

  if (method === "list_tabs") {
    const tabs = await chrome.tabs.query({});
    return tabs
      .filter((t) => t.id !== undefined && isAllowedHttpUrl(t.url))
      .map((t) => ({
        id: String(t.id),
        title: t.title || "",
        url: t.url || "",
        active: Boolean(t.active),
      }));
  }

  if (method === "switch_tab") {
    const parsed = Number(params?.tab_id);
    if (!Number.isInteger(parsed) || parsed < 0) {
      throw new Error("switch_tab requires a valid numeric tab_id");
    }
    const existing = await chrome.tabs.get(parsed);
    assertTabScriptable(existing);
    const tab = await chrome.tabs.update(parsed, { active: true });
    if (tab?.windowId !== undefined) {
      await chrome.windows.update(tab.windowId, { focused: true }).catch(() => {});
    }
    await setState({ lastAction: `Switched to tab "${tab?.title || parsed}"` });
    return `Switched to browser tab ${parsed}: "${tab?.title || ""}" (${tab?.url || ""}) via Overfly Extension`;
  }

  if (method === "new_tab") {
    const url = String(params?.url || "").trim();
    if (!isAllowedHttpUrl(url)) {
      throw new Error("Only http:// and https:// URLs are allowed");
    }
    const created = await chrome.tabs.create({ url, active: true });
    const deadline = Date.now() + 3500;
    while (created.id !== undefined && Date.now() < deadline) {
      await new Promise((r) => setTimeout(r, 140));
      const updated = await chrome.tabs.get(created.id).catch(() => null);
      if (!updated || updated.status === "complete") break;
    }
    const finalTab =
      created.id !== undefined
        ? await chrome.tabs.get(created.id).catch(() => created)
        : created;
    await setState({ lastAction: `Opened new tab ${url}` });
    return {
      id: String(finalTab.id ?? ""),
      title: finalTab.title || "",
      url: finalTab.url || url,
    };
  }

  if (method === "inspect_page") {
    const tab = await resolveTargetTab(params?.tab_id);
    assertTabScriptable(tab);
    const [exec] = await chrome.scripting.executeScript({
      target: { tabId: tab.id },
      func: pageInspectDom,
    });
    const data = exec?.result;
    if (!data) throw new Error("Failed reading page DOM (cannot script internal pages)");
    await setState({ lastAction: `Inspected ${tab.title || tab.url}` });
    return {
      port: settings.port,
      tab_id: String(tab.id),
      title: data.title || tab.title || "",
      url: data.url || tab.url || "",
      elements: data.elements || [],
      text_excerpt: data.text_excerpt || "",
    };
  }

  if (method === "read_page_text") {
    const tab = await resolveTargetTab(params?.tab_id);
    assertTabScriptable(tab);
    const [exec] = await chrome.scripting.executeScript({
      target: { tabId: tab.id },
      func: pageReadText,
    });
    const data = exec?.result;
    if (!data) throw new Error("Failed reading page text");
    await setState({ lastAction: `Read ${tab.title || tab.url}` });
    return `Title: ${data.title}\nURL: ${data.url}\n\n${data.text}`;
  }

  if (method === "navigate") {
    const url = String(params?.url || "").trim();
    if (!isAllowedHttpUrl(url)) {
      throw new Error("Only http:// and https:// URLs are allowed");
    }
    const tab = await resolveTargetTab(params?.tab_id);
    await chrome.tabs.update(tab.id, { url, active: true });
    // Wait up to 3.5 s for navigation completion
    const deadline = Date.now() + 3500;
    while (Date.now() < deadline) {
      await new Promise((r) => setTimeout(r, 140));
      const updated = await chrome.tabs.get(tab.id);
      if (updated.status === "complete") break;
    }
    await setState({ lastAction: `Navigated to ${url}` });
    return `Navigated browser tab to ${url} (via Overfly Extension)`;
  }

  if (method === "click_element") {
    const index = Number(params?.index);
    const tab = await resolveTargetTab(params?.tab_id);
    assertTabScriptable(tab);
    const [locExec] = await chrome.scripting.executeScript({
      target: { tabId: tab.id },
      func: pageLocateNode,
      args: [index, false],
    });
    const loc = locExec?.result;
    if (!loc?.ok) throw new Error(loc?.error || `Element [cdp:${index}] not found`);

    if (settings.trustedInput) {
      try {
        await withDebugger(tab.id, async (send) => {
          await send("Input.dispatchMouseEvent", { type: "mouseMoved", x: loc.x, y: loc.y });
          await send("Input.dispatchMouseEvent", {
            type: "mousePressed",
            x: loc.x,
            y: loc.y,
            button: "left",
            clickCount: 1,
          });
          await send("Input.dispatchMouseEvent", {
            type: "mouseReleased",
            x: loc.x,
            y: loc.y,
            button: "left",
            clickCount: 1,
          });
        });
        await setState({ lastAction: `Trusted-clicked "${loc.label}"` });
        return `Trusted-clicked DOM element [cdp:${index}] "${loc.label}" via Overfly Extension`;
      } catch {
        // Fall through to scripting click if debugger permission was dismissed
      }
    }

    const [fbExec] = await chrome.scripting.executeScript({
      target: { tabId: tab.id },
      func: pageFallbackClick,
      args: [index],
    });
    if (!fbExec?.result?.ok) throw new Error(fbExec?.result?.error || "Click failed");
    await setState({ lastAction: `Clicked "${fbExec.result.label}"` });
    return `Clicked DOM element [cdp:${index}] "${fbExec.result.label}" via Overfly Extension`;
  }

  if (method === "type_into_element") {
    const index = Number(params?.index);
    const text = String(params?.text ?? "");
    const submit = Boolean(params?.submit);
    const clear = params?.clear !== undefined ? Boolean(params.clear) : true;
    const tab = await resolveTargetTab(params?.tab_id);
    assertTabScriptable(tab);

    const [locExec] = await chrome.scripting.executeScript({
      target: { tabId: tab.id },
      func: pageLocateNode,
      args: [index, clear],
    });
    const loc = locExec?.result;
    if (!loc?.ok) throw new Error(loc?.error || `Element [cdp:${index}] not found`);

    if (settings.trustedInput) {
      try {
        await withDebugger(tab.id, async (send) => {
          await send("Input.dispatchMouseEvent", { type: "mouseMoved", x: loc.x, y: loc.y });
          await send("Input.dispatchMouseEvent", {
            type: "mousePressed",
            x: loc.x,
            y: loc.y,
            button: "left",
            clickCount: 1,
          });
          await send("Input.dispatchMouseEvent", {
            type: "mouseReleased",
            x: loc.x,
            y: loc.y,
            button: "left",
            clickCount: 1,
          });
          if (clear) {
            await chrome.scripting.executeScript({
              target: { tabId: tab.id },
              func: pageLocateNode,
              args: [index, true],
            });
            await send("Input.dispatchKeyEvent", {
              type: "rawKeyDown",
              key: "a",
              code: "KeyA",
              windowsVirtualKeyCode: 65,
              nativeVirtualKeyCode: 65,
              modifiers: 2,
            });
            await send("Input.dispatchKeyEvent", {
              type: "keyUp",
              key: "a",
              code: "KeyA",
              windowsVirtualKeyCode: 65,
              nativeVirtualKeyCode: 65,
              modifiers: 2,
            });
            await send("Input.dispatchKeyEvent", {
              type: "rawKeyDown",
              key: "Backspace",
              code: "Backspace",
              windowsVirtualKeyCode: 8,
              nativeVirtualKeyCode: 8,
            });
            await send("Input.dispatchKeyEvent", {
              type: "keyUp",
              key: "Backspace",
              code: "Backspace",
              windowsVirtualKeyCode: 8,
              nativeVirtualKeyCode: 8,
            });
          }
          if (text.length > 0) {
            await send("Input.insertText", { text });
          }
          if (submit) {
            await send("Input.dispatchKeyEvent", {
              type: "rawKeyDown",
              key: "Enter",
              code: "Enter",
              windowsVirtualKeyCode: 13,
              nativeVirtualKeyCode: 13,
              text: "\r",
              unmodifiedText: "\r",
            });
            await send("Input.dispatchKeyEvent", {
              type: "char",
              key: "Enter",
              code: "Enter",
              windowsVirtualKeyCode: 13,
              nativeVirtualKeyCode: 13,
              text: "\r",
              unmodifiedText: "\r",
            });
            await send("Input.dispatchKeyEvent", {
              type: "keyUp",
              key: "Enter",
              code: "Enter",
              windowsVirtualKeyCode: 13,
              nativeVirtualKeyCode: 13,
            });
          }
        });
        await setState({ lastAction: `Trusted-typed into [cdp:${index}]` });
        return `Trusted-typed into [cdp:${index}]${clear ? " (cleared first)" : ""}${submit ? " and pressed Enter" : ""} via Overfly Extension`;
      } catch {
        // Fall through to scripting fallback
      }
    }

    const [fbExec] = await chrome.scripting.executeScript({
      target: { tabId: tab.id },
      func: pageFallbackType,
      args: [index, text, submit, clear],
    });
    if (!fbExec?.result?.ok) throw new Error(fbExec?.result?.error || "Type failed");
    await setState({ lastAction: `Typed into [cdp:${index}]` });
    return `Typed into [cdp:${index}]${clear ? " (cleared first)" : ""}${submit ? " and submitted" : ""} via Overfly Extension`;
  }

  throw new Error(`Unsupported extension bridge method '${method}'`);
}

function closeSocket() {
  if (activeSocket) {
    try {
      activeSocket.close();
    } catch {
      // ignore
    }
    activeSocket = null;
  }
  void detachAllDebuggers();
}

async function ensureConnected() {
  const settings = await getSettings();
  if (!settings.enabled) {
    closeSocket();
    await setState({ connectionState: "disabled", lastError: "" });
    return;
  }
  if (activeSocket && activeSocket.readyState === WebSocket.OPEN) {
    return;
  }
  if (connecting) {
    return;
  }

  connecting = true;
  closeSocket();
  const wsUrl = `ws://127.0.0.1:${settings.port}/ws`;
  try {
    const ws = new WebSocket(wsUrl);
    activeSocket = ws;

    ws.addEventListener("open", async () => {
      connecting = false;
      await setState({ connectionState: "connected", lastError: "" });
    });

    ws.addEventListener("message", async (event) => {
      let req;
      try {
        req = JSON.parse(String(event.data));
      } catch {
        return;
      }
      const id = req?.id;
      const method = req?.method;
      if (id === undefined || !method) return;

      try {
        const result = await handleRpc(method, req.params || {});
        if (ws.readyState === WebSocket.OPEN) {
          ws.send(JSON.stringify({ id, ok: true, result }));
        }
      } catch (err) {
        const message = err instanceof Error ? err.message : String(err);
        await setState({ lastError: message });
        if (ws.readyState === WebSocket.OPEN) {
          ws.send(JSON.stringify({ id, ok: false, error: message }));
        }
      }
    });

    ws.addEventListener("close", async () => {
      connecting = false;
      if (activeSocket === ws) {
        activeSocket = null;
      }
      await detachAllDebuggers();
      const current = await getSettings();
      await setState({
        connectionState: current.enabled ? "disconnected" : "disabled",
      });
    });

    ws.addEventListener("error", async () => {
      connecting = false;
      await setState({
        connectionState: "disconnected",
        lastError: `Waiting for Overfly on 127.0.0.1:${settings.port}`,
      });
    });
  } catch (err) {
    connecting = false;
    await setState({
      connectionState: "disconnected",
      lastError: err instanceof Error ? err.message : String(err),
    });
  }
}

async function scheduleKeepalive() {
  await chrome.alarms.create("overfly-bridge-keepalive", { periodInMinutes: 0.5 });
}

chrome.runtime.onInstalled.addListener(async () => {
  await scheduleKeepalive();
  await ensureConnected();
});

chrome.runtime.onStartup.addListener(async () => {
  await scheduleKeepalive();
  await ensureConnected();
});

chrome.alarms.onAlarm.addListener(async (alarm) => {
  if (alarm.name === "overfly-bridge-keepalive") {
    await ensureConnected();
  }
});

chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
  (async () => {
    try {
      if (message?.type === "get_status") {
        await ensureConnected();
        const s = await getSettings();
        sendResponse({ ok: true, ...s });
        return;
      }
      if (message?.type === "set_settings") {
        const patch = {};
        if (typeof message.enabled === "boolean") patch.enabled = message.enabled;
        if (typeof message.trustedInput === "boolean") patch.trustedInput = message.trustedInput;
        if (message.port !== undefined) {
          patch.port = normalizePort(message.port);
        }
        await chrome.storage.local.set(patch);
        closeSocket();
        await ensureConnected();
        const s = await getSettings();
        sendResponse({ ok: true, ...s });
        return;
      }
      if (message?.type === "reconnect") {
        closeSocket();
        await ensureConnected();
        const s = await getSettings();
        sendResponse({ ok: true, ...s });
        return;
      }
      sendResponse({ ok: false, error: "Unknown message" });
    } catch (err) {
      sendResponse({ ok: false, error: err instanceof Error ? err.message : String(err) });
    }
  })();
  return true;
});

// Connect immediately when service worker boots
(async () => {
  try {
    await scheduleKeepalive();
    await ensureConnected();
  } catch {
    // Non-fatal boot connect retry handled by alarm
  }
})();
