const statusBadge = document.getElementById("statusBadge");
const statusText = document.getElementById("statusText");
const lastAction = document.getElementById("lastAction");
const enabledToggle = document.getElementById("enabledToggle");
const trustedToggle = document.getElementById("trustedToggle");
const portInput = document.getElementById("portInput");
const reconnectBtn = document.getElementById("reconnectBtn");

function renderState(res) {
  if (!res || !res.ok) {
    statusBadge.textContent = "Error";
    statusBadge.className = "badge badge-off";
    statusText.textContent = res?.error || "Extension worker unavailable";
    return;
  }

  enabledToggle.checked = Boolean(res.enabled);
  trustedToggle.checked = Boolean(res.trustedInput);
  portInput.value = String(res.port || 17373);

  if (res.connectionState === "connected") {
    statusBadge.textContent = "Connected";
    statusBadge.className = "badge badge-on";
    statusText.textContent = `Connected to local Overfly on 127.0.0.1:${res.port}`;
  } else if (res.connectionState === "disabled") {
    statusBadge.textContent = "Paused";
    statusBadge.className = "badge badge-off";
    statusText.textContent = "Bridge paused by user";
  } else {
    statusBadge.textContent = "Waiting";
    statusBadge.className = "badge badge-off";
    statusText.textContent = res.lastError || `Launch Overfly (listening on 127.0.0.1:${res.port})`;
  }

  lastAction.textContent = res.lastAction ? `Last: ${res.lastAction}` : "";
}

async function refresh() {
  const res = await chrome.runtime.sendMessage({ type: "get_status" });
  renderState(res);
}

async function saveSettings() {
  const parsedPort = Math.trunc(Number(portInput.value));
  const safePort =
    Number.isInteger(parsedPort) && parsedPort >= 1024 && parsedPort <= 65535
      ? parsedPort
      : 17373;
  portInput.value = String(safePort);
  const res = await chrome.runtime.sendMessage({
    type: "set_settings",
    enabled: enabledToggle.checked,
    trustedInput: trustedToggle.checked,
    port: safePort,
  });
  renderState(res);
}

enabledToggle.addEventListener("change", async () => {
  await saveSettings();
});

trustedToggle.addEventListener("change", async () => {
  await saveSettings();
});

portInput.addEventListener("change", async () => {
  await saveSettings();
});

reconnectBtn.addEventListener("click", async () => {
  statusText.textContent = "Reconnecting…";
  const res = await chrome.runtime.sendMessage({ type: "reconnect" });
  renderState(res);
});

refresh();
