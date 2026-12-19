# Overfly Browser Bridge (Chrome / Edge / Brave Extension)

Connects your **already-open, already-logged-in** Chrome, Edge, or Brave tabs directly to Overfly (`overfly.exe` and `overfly-cli mcp`) without restarting your browser or passing `--remote-debugging-port=9222`.

## 30-Second Setup

1. Download **`overfly-browser-extension.zip`** from the [latest Overfly GitHub Release](https://github.com/kruturaj-20/overfly/releases/latest) and extract it (or use the `browser-extension/` folder from this repository).
2. Open **`chrome://extensions`** (or **`edge://extensions`** / **`brave://extensions`**).
3. Turn **Developer mode** ON (top-right toggle).
4. Click **Load unpacked** and select the extracted `browser-extension` folder.
5. Launch **Overfly** (`overfly.exe`) — the extension badge turns green (**`ON`**) automatically.

## Supported Capabilities

- Multi-tab control: list tabs (`browser_list_tabs`), switch tabs (`browser_switch_tab`), open new `http(s)` tabs (`browser_new_tab`), and target any tab by optional `tab_id`.
- Zero-DOM-mutation inspection (`browser_inspect`) traversing open Shadow DOM, same-origin `<iframe>`s, and accessibility landmarks.
- Trusted browser input (`isTrusted === true`) via `chrome.debugger` (`browser_click`, `browser_type` with `clear=true` default, `browser_navigate`, `browser_read`).

## Security

- Connects strictly to local loopback **`ws://127.0.0.1:17373/ws`** using an OS-CSPRNG session token.
- Overfly's Rust bridge validates the browser-enforced `Origin` header (`chrome-extension://` / `edge-extension://` only) and rejects all web origins (`403 Forbidden`).
- Enforces strict `http://` and `https://` URL allowlisting (`javascript:`, `file://`, `chrome://`, and `edge://` are blocked).
- Detaches `chrome.debugger` automatically on tab close, navigation error, or bridge disconnect.
- Toggle **Enable Bridge** OFF in the popup anytime to disconnect immediately.
