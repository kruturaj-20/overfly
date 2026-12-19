import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import ts from "typescript";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");

function loadTsModule(relPath, mocks = {}) {
  const absPath = path.resolve(repoRoot, relPath);
  const src = fs
    .readFileSync(absPath, "utf8")
    .replace(/import\.meta\.env/g, "({})");
  const { outputText } = ts.transpileModule(src, {
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      target: ts.ScriptTarget.ES2022,
      esModuleInterop: true,
    },
  });
  const mod = { exports: {} };
  const customRequire = (spec) => {
    if (spec in mocks) return mocks[spec];
    if (spec.startsWith(".")) {
      const candidate = path.resolve(path.dirname(absPath), spec);
      for (const ext of ["", ".ts", ".tsx", "/index.ts"]) {
        if (fs.existsSync(candidate + ext)) {
          return loadTsModule(path.relative(repoRoot, candidate + ext), mocks);
        }
      }
    }
    throw new Error(`Unexpected import '${spec}' from ${relPath}`);
  };
  const fn = new Function("module", "exports", "require", outputText);
  fn(mod, mod.exports, customRequire);
  return mod.exports;
}

const tauriMocks = {
  "../bridge/tauriOverfly": {
    proxyProviderHttp: async () => ({ status: 200, body: "{}" }),
  },
};

const providerMod = loadTsModule("src/types/provider.ts", tauriMocks);
const geminiMod = loadTsModule("src/providers/gemini.ts", tauriMocks);
const openaiCompatMod = loadTsModule("src/providers/openaiCompat.ts", tauriMocks);
const safetyMod = loadTsModule("src/agent/safety.ts", tauriMocks);

test("Gemini REST request authenticates via x-goog-api-key header, never ?key= query string", () => {
  const fakeKey = "AIzaSyTestHeaderOnlyKey1234567890";
  const req = geminiMod.buildGeminiRestRequest("gemini-2.5-flash", `  ${fakeKey}  `, {
    contents: [{ role: "user", parts: [{ text: "hello" }] }],
  });

  assert.equal(
    req.url,
    "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent",
  );
  assert.ok(!req.url.includes("?key="), "Gemini URL must not contain ?key=");
  assert.ok(!req.url.includes(fakeKey), "Gemini URL must not contain API key");
  assert.equal(req.method, "POST");
  assert.equal(req.headers["x-goog-api-key"], fakeKey);
  assert.equal(req.headers["Content-Type"], "application/json");
});

test("redactSecrets scrubs API keys, Bearer tokens, and ?key= query params", () => {
  const raw =
    "Failed GET https://example.com/v1?key=AIzaSySecret1234567890&foo=1 | " +
    "Authorization: Bearer sk-proj-99887766554433 | " +
    "x-api-key: sk-ant-secret1234567890 | gsk_secretgroq1234567890";
  const clean = providerMod.redactSecrets(raw);

  assert.ok(!clean.includes("AIzaSySecret1234567890"));
  assert.ok(!clean.includes("sk-proj-99887766554433"));
  assert.ok(!clean.includes("sk-ant-secret1234567890"));
  assert.ok(!clean.includes("gsk_secretgroq1234567890"));
  assert.ok(clean.includes("[REDACTED]"));
});

test("first-run provider setup detection identifies unconfigured vs ready states", () => {
  const blank = {
    ...providerMod.DEFAULT_PROVIDER_CONFIG,
    provider: "gemini",
    geminiApiKey: "",
    openaiApiKey: "",
    anthropicApiKey: "",
    customApiKey: "",
    customPresetKeys: {},
  };
  assert.equal(providerMod.hasAnyCloudApiKey(blank), false);
  assert.equal(providerMod.isActiveProviderConfigured(blank, false), false);

  const ollamaCfg = { ...blank, provider: "ollama" };
  assert.equal(providerMod.isActiveProviderConfigured(ollamaCfg, false), false);
  assert.equal(providerMod.isActiveProviderConfigured(ollamaCfg, true), true);

  const geminiCfg = { ...blank, geminiApiKey: "AIzaSyConfiguredKey123456789" };
  assert.equal(providerMod.hasAnyCloudApiKey(geminiCfg), true);
  assert.equal(providerMod.isActiveProviderConfigured(geminiCfg, false), true);
});

test("classifyToolRisk routes destructive actions (window close, delete click, terminal) to Review Bar", () => {
  const closeRisk = safetyMod.classifyToolRisk(
    { id: "1", name: "window_control", args: { hwnd: 123, action: "close" } },
    "close notepad",
  );
  assert.ok(closeRisk !== null);
  assert.equal(closeRisk.riskTier, "always-confirm");

  const snapRisk = safetyMod.classifyToolRisk(
    { id: "2", name: "window_control", args: { hwnd: 123, action: "snap_left" } },
    "snap notepad left",
  );
  assert.equal(snapRisk, null);

  const folderRisk = safetyMod.classifyToolRisk(
    { id: "3", name: "open_folder", args: { folder: "downloads" } },
    "open downloads",
  );
  assert.equal(folderRisk, null);

  const termRisk = safetyMod.classifyToolRisk(
    { id: "4", name: "run_terminal", args: { command: "dir" } },
    "list files",
  );
  assert.ok(termRisk !== null);
  assert.equal(termRisk.riskTier, "always-confirm");
});

test("browser extension enforces http/https allowlist and has no hardcoded dev path in README", () => {
  const sw = fs.readFileSync(path.join(repoRoot, "browser-extension/service-worker.js"), "utf8");
  const readme = fs.readFileSync(path.join(repoRoot, "browser-extension/README.md"), "utf8");
  assert.ok(sw.includes("function isAllowedHttpUrl"));
  assert.ok(sw.includes("function assertTabScriptable"));
  assert.ok(sw.includes("detachAllDebuggers"));
  assert.ok(!sw.includes("innerHTML"));
  assert.ok(!readme.includes("E:\\overfly"));
});

test("recoverTextToolCalls parses Python-style True/False/None booleans and preserves quoted strings", () => {
  const allowed = [
    { name: "type_text", description: "", parameters: { type: "object", properties: {} } },
    { name: "browser_type", description: "", parameters: { type: "object", properties: {} } },
  ];
  const raw =
    '{"name": "type_text", "parameters": {"element_index": 0, "submit": False, "text": "overfly v1.0 False"}}';
  const calls = openaiCompatMod.recoverTextToolCalls(raw, allowed, "test");
  assert.equal(calls.length, 1);
  assert.equal(calls[0].name, "type_text");
  assert.equal(calls[0].args.element_index, 0);
  assert.equal(calls[0].args.submit, false);
  assert.equal(calls[0].args.text, "overfly v1.0 False");
});
