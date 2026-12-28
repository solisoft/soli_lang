// Soli WebAssembly Playground — Main Thread Controller
//
// Instant-navigation (`/__soli/nav.js` + prefetch + `soli:load`) aware:
// - External scripts run once per tab while `nav.js` swaps `<body>` on every
//   link click. `syncPlayground()` mounts onto `.pg-page` on initial load and
//   after every `soli:load`, and tears down the running Web Worker + timers as
//   soon as the user navigates away to another page.
// - `compiledWasmModule` stays cached across `soli:load` visits so returning to
//   `/playground` boots a fresh sandboxed Worker in <10 ms with zero re-fetch.
(function () {
  "use strict";

  const WATCHDOG_MS = 3000;
  const HLJS_CORE_SRC = "https://cdnjs.cloudflare.com/ajax/libs/highlight.js/11.9.0/highlight.min.js";
  const HLJS_ERB_SRC = "https://cdnjs.cloudflare.com/ajax/libs/highlight.js/11.9.0/languages/erb.min.js";

  const PRESETS = {
    tour: {
      script: `# Welcome to Soli — running 100% locally in your browser via WebAssembly!
# Press Ctrl+Enter (or click Run) to execute on the Rust Bytecode VM.

class Release
  new(name: String, req_per_sec: Int)
    @name = name
    @req_per_sec = req_per_sec
  end

  def summary -> String
    "#{@name} -> #{@req_per_sec} req/s"
  end
end

def double(n: Int) -> Int
  n * 2
end

def add_bonus(n: Int) -> Int
  n + 117152
end

peak = 100000 |> double |> add_bonus
rel = Release.new("Soli Bytecode VM", peak)
println(rel.summary)

stacks = [
  { "name": "Soli", "rps": 298020 },
  { "name": "Phoenix", "rps": 72263 },
  { "name": "Rails 8", "rps": 25024 }
]

println("\\nRelative throughput vs Rails 8:")
for s in stacks
  ratio = (float(s["rps"]) / 25024.0).round(1)
  println("  • #{s["name"]}: #{ratio}x")
end
`,
      template: "",
    },

    matching: {
      script: `# Algebraic Enums & Exhaustive Pattern Matching with Guards

enum PaymentState
  Paid(tx_id: String, cents: Int),
  Pending(reason: String),
  Declined(status: String)
end

def describe_payment(state) -> String
  match state
    PaymentState.Paid(tx, cents) if cents >= 10000 =>
      "High-value payment confirmed (tx: " + tx + ")",
    PaymentState.Paid(tx, _) =>
      "Payment confirmed (tx: " + tx + ")",
    PaymentState.Pending(reason) =>
      "Awaiting confirmation: " + reason,
    PaymentState.Declined(status) =>
      "Declined by issuer (" + status + ")",
  end
end

events = [
  PaymentState.Paid("pi_3Q9xLm", 24900),
  PaymentState.Pending("3D Secure challenge"),
  PaymentState.Declined("HTTP 402 · insufficient_funds")
]

for ev in events
  println("[" + ev.variant() + "] " + describe_payment(ev))
end
`,
      template: "",
    },

    money: {
      script: `# Native ISO-4217 Decimal-Safe Money (zero floating-point drift)

subtotal = Money.new("99.95", "EUR")
vat = Money.mul(subtotal, 0.2)
total = Money.add(subtotal, vat)

println("Subtotal : " + Money.format(subtotal, { "locale": "fr" }))
println("VAT (20%): " + Money.format(vat, { "locale": "fr" }))
println("Total    : " + Money.format(total, { "locale": "fr" }))

# Split 100.00 EUR across 3 installments without losing a single cent:
println("\\n3-way lossless installment split of 100.00 EUR:")
shares = Money.allocate(Money.new("100.00", "EUR"), [1, 1, 1])
for part, idx in shares
  println("  Installment #" + str(idx + 1) + ": " + Money.format(part))
end
`,
      template: "",
    },

    crypto: {
      script: `# Built-in HMAC Webhook Verification, Signed JWTs & Schema Validation

# 1. Verify a Stripe-style HMAC-SHA256 webhook signature (no external SDK)
webhook_secret = "whsec_demo_9f86d081884c7d659a2feaa0c55ad015"
raw_body = JSON.stringify({ "event": "invoice.paid", "amount": 4990 })
signature = Crypto.hmac(raw_body, webhook_secret)

println("Payload  : " + raw_body)
println("HMAC-256 : " + signature)
println("Verified : " + str(secure_compare(signature, Crypto.hmac(raw_body, webhook_secret))))

# 2. Sign & verify an HS256 JWT (requires >= 32-byte secret per SEC-054)
jwt_secret = "0123456789abcdef0123456789abcdef_soli_playground_key"
token = JWT.sign({ "sub": "usr_42", "role": "owner" }, jwt_secret, { "expires_in": 3600 })
claims = JWT.verify(token, jwt_secret)
println("\\nJWT sub  : " + claims["sub"] + " (role: " + claims["role"] + ")")

# 3. Validate untrusted input with V
schema = V.hash({
  "email": V.string().email().required(),
  "seats": V.int().min(1).max(50).required()
})
validation_res = validate({ "email": "team@solisoft.net", "seats": 8 }, schema)
println("Valid?   : " + str(validation_res["valid"]))
`,
      template: "",
    },

    template: {
      script: `# ERB View Rendering (.html.slv) on the Bytecode VM
# Assign a \`render_data\` Hash — its keys become variables in view.html.slv,
# and any helper \`def\` you write here is directly callable in the template!

def badge_color(status: String) -> String
  match status
    "paid" => "#10b981",
    "pending" => "#f97316",
    _ => "#71717a",
  end
end

invoices = [
  {
    "number": "INV-2026-041",
    "customer": "Atelier Lumiere",
    "total": Money.format(Money.new("1450.00", "EUR")),
    "status": "paid"
  },
  {
    "number": "INV-2026-042",
    "customer": "Nordic Freight",
    "total": Money.format(Money.new("680.50", "EUR")),
    "status": "pending"
  },
  {
    "number": "INV-2026-043",
    "customer": "Studio Kaze",
    "total": Money.format(Money.new("3200.00", "EUR")),
    "status": "paid"
  }
]

render_data = {
  "heading": "Factur-X Invoices",
  "invoices": invoices,
  "script_attempt": "<script>alert('escaped automatically by <%= %>')</script>"
}

println("Rendered " + str(len(invoices)) + " invoices into view.html.slv -> see View Preview tab!")
`,
      template: `<style>
  body { font-family: system-ui, -apple-system, sans-serif; background: #09090b; color: #fafafa; padding: 24px; margin: 0; }
  h2 { margin: 0 0 6px; font-size: 1.25rem; }
  .sub { color: #a1a1aa; font-size: 0.85rem; margin-bottom: 18px; }
  table { width: 100%; border-collapse: collapse; background: #141418; border-radius: 10px; overflow: hidden; font-size: 0.88rem; }
  th { text-align: left; padding: 10px 14px; background: #1c1c22; color: #a1a1aa; font-size: 0.75rem; text-transform: uppercase; }
  td { padding: 10px 14px; border-top: 1px solid rgba(255,255,255,0.07); }
  .pill { display: inline-block; padding: 2px 9px; border-radius: 999px; font-size: 0.74rem; font-weight: 600; color: #09090b; }
  .note { margin-top: 16px; padding: 10px 12px; border-radius: 8px; background: rgba(249,115,22,0.12); color: #fdba74; font-size: 0.8rem; font-family: monospace; }
</style>

<h2><%= heading %></h2>
<p class="sub"><%= len(invoices) %> records rendered on Soli's Bytecode VM</p>

<table>
  <thead>
    <tr><th>Invoice</th><th>Customer</th><th>Status</th><th>Amount</th></tr>
  </thead>
  <tbody>
    <% for inv in invoices %>
    <tr>
      <td><strong><%= inv["number"] %></strong></td>
      <td><%= inv["customer"] %></td>
      <td><span class="pill" style="background: <%= badge_color(inv["status"]) %>"><%= inv["status"] %></span></td>
      <td><%= inv["total"] %></td>
    </tr>
    <% end %>
  </tbody>
</table>

<div class="note">Auto-escaped XSS test: <%= script_attempt %></div>
`,
    },

    guardrails: {
      script: `# Gradual Type Checker (\`soli check\`) & Idiom Linter (\`soli lint\`)
# Inspect the "Check & Lint" tab on the right — then fix the bug and re-run!

def compute_discount(price: Int, percent: Int) -> Int
  price - (price * percent / 100)
end

# 1. Clean typed call:
println("Discounted price: " + str(compute_discount(120, 15)))

# 2. Idiom lint warning (\`idiom/nil-comparison\`): prefer \`!coupon.nil?\` over \`!= nil\`
coupon = "LAUNCH15"
if coupon != nil
  println("Applied coupon  : " + coupon)
end

# 3. Try uncommenting the line below to trigger a compile-time type error:
# bad = compute_discount("120", 15)
`,
      template: "",
    },

    sandbox: {
      script: `# Security Sandbox Verification
# Everything here runs inside an air-gapped WebAssembly Worker in YOUR browser.
# Zero code ever runs on the Soli server, and every dangerous capability is blocked:

probes = [
  { "label": "File.read('/etc/passwd')",       "fn": fn() { File.read("/etc/passwd") } },
  { "label": "Trusted.read('/etc/hosts')",     "fn": fn() { Trusted.read("/etc/hosts") } },
  { "label": "slurp('config/database.toml')",  "fn": fn() { slurp("config/database.toml") } },
  { "label": "barf('/tmp/pwn', 'x')",          "fn": fn() { barf("/tmp/pwn", "x") } },
  { "label": "System.shell('uname -a')",       "fn": fn() { System.shell("uname -a") } },
  { "label": "System.run_sync(['id'])",        "fn": fn() { System.run_sync(["id"]) } },
  { "label": "HTTP.get('https://example.com')","fn": fn() { HTTP.get("https://example.com") } },
  { "label": "getenv('SECRET_KEY_BASE')",      "fn": fn() { getenv("SECRET_KEY_BASE") } }
]

println("Running 8 sandbox escape probes...\\n")

blocked = 0
for probe in probes
  try
    probe["fn"]()
    println("  [FAIL] " + probe["label"] + " unexpectedly succeeded!")
  catch err
    blocked = blocked + 1
    println("  [BLOCKED] " + probe["label"])
    println("            ↳ " + str(err))
  end
end

println("\\nResult: " + str(blocked) + "/" + str(len(probes)) + " capabilities deterministically blocked.")
`,
      template: "",
    },
  };

  // Cached across `soli:load` instant-navigation visits within the same tab.
  let compiledWasmModule = null;
  let compilePromise = null;
  let mountedRoot = null;
  let unmountCurrent = null;

  function loadScriptOnce(id, src, cb) {
    let el = document.getElementById(id);
    if (el) {
      if (el.dataset.loaded === "1") { cb(); return; }
      el.addEventListener("load", cb, { once: true });
      return;
    }
    el = document.createElement("script");
    el.id = id;
    el.src = src;
    el.addEventListener("load", () => {
      el.dataset.loaded = "1";
      cb();
    }, { once: true });
    document.head.appendChild(el);
  }

  function ensureHighlightJs(onReady) {
    if (typeof window.hljs !== "undefined" && window.hljs.getLanguage("ruby")) {
      if (window.hljs.getLanguage("erb")) {
        onReady();
      } else {
        loadScriptOnce("__pg-hljs-erb", HLJS_ERB_SRC, onReady);
      }
      return;
    }
    loadScriptOnce("__pg-hljs-core", HLJS_CORE_SRC, () => {
      loadScriptOnce("__pg-hljs-erb", HLJS_ERB_SRC, onReady);
    });
  }

  async function compileWasmOnce(wasmUrl) {
    if (compiledWasmModule) return compiledWasmModule;
    if (compilePromise) return compilePromise;
    compilePromise = (async () => {
      const res = await fetch(wasmUrl);
      if (!res.ok) {
        throw new Error("HTTP " + res.status + " loading " + wasmUrl);
      }
      if (WebAssembly.compileStreaming) {
        try {
          compiledWasmModule = await WebAssembly.compileStreaming(res.clone());
          return compiledWasmModule;
        } catch (_e) {
          // Fallback when Content-Type is not application/wasm
        }
      }
      const bytes = await res.arrayBuffer();
      compiledWasmModule = await WebAssembly.compile(bytes);
      return compiledWasmModule;
    })().catch((err) => {
      compilePromise = null;
      throw err;
    });
    return compilePromise;
  }

  function mountPlayground(root) {
    const cfg = window.__SOLI_PLAYGROUND_CONFIG || {
      wasmUrl: "/wasm/soli_playground_bg.wasm",
      workerUrl: "/js/playground-worker.js",
    };

    const statusDot = root.querySelector("#pg-status-dot");
    const statusText = root.querySelector("#pg-runtime-status");
    const presetSelect = root.querySelector("#pg-preset-select");
    const toggleViewBtn = root.querySelector("#pg-toggle-view-btn");
    const fmtBtn = root.querySelector("#pg-fmt-btn");
    const shareBtn = root.querySelector("#pg-share-btn");
    const stopBtn = root.querySelector("#pg-stop-btn");
    const runBtn = root.querySelector("#pg-run-btn");
    const enforceTypesInput = root.querySelector("#pg-enforce-types");

    const scriptWrap = root.querySelector("#pg-script-wrap");
    const scriptGutter = root.querySelector("#pg-script-gutter");
    const scriptPre = root.querySelector("#pg-script-pre");
    const scriptHl = root.querySelector("#pg-script-hl");
    const scriptInput = root.querySelector("#pg-script-input");

    const templateWrap = root.querySelector("#pg-template-wrap");
    const templateGutter = root.querySelector("#pg-template-gutter");
    const templatePre = root.querySelector("#pg-template-pre");
    const templateHl = root.querySelector("#pg-template-hl");
    const templateInput = root.querySelector("#pg-template-input");
    const viewFileTab = root.querySelector("#pg-view-file-tab");
    const fileTabs = Array.from(root.querySelectorAll(".pg-file-tab"));

    const outTabs = Array.from(root.querySelectorAll(".pg-out-tab"));
    const previewTab = root.querySelector("#pg-preview-tab");
    const diagBadge = root.querySelector("#pg-diag-badge");
    const timingEl = root.querySelector("#pg-timing");
    const clearBtn = root.querySelector("#pg-clear-btn");

    const panelConsole = root.querySelector("#pg-panel-console");
    const panelDiag = root.querySelector("#pg-panel-diagnostics");
    const panelPreview = root.querySelector("#pg-panel-preview");

    const consoleOut = root.querySelector("#pg-console-out");
    const diagList = root.querySelector("#pg-diag-list");
    const previewFrame = root.querySelector("#pg-preview-frame");
    const previewSource = root.querySelector("#pg-preview-source");
    const toggleRawHtmlBtn = root.querySelector("#pg-toggle-raw-html");

    if (!scriptInput) return () => {};

    let disposed = false;
    let worker = null;
    let workerReady = false;
    let soliVersion = "";
    let reqSeq = 0;
    const pending = new Map();
    let activeRunId = null;
    let watchdogTimer = null;
    let checkDebounce = null;
    let viewEnabled = false;
    let showingRawHtml = false;
    let initialAutoRunDone = false;
    // A run asked for while another one (or the Worker's boot) is in flight:
    // choosing an example during a run used to be dropped, leaving the new
    // example's View Preview tab on an empty frame.
    let rerunQueued = false;

    // ---- Editor & Ruby Syntax Highlighting ----
    function syncEditorScroll(textarea, gutter, pre) {
      gutter.scrollTop = textarea.scrollTop;
      if (pre) {
        pre.scrollTop = textarea.scrollTop;
        pre.scrollLeft = textarea.scrollLeft;
      }
    }

    function highlightEditor(textarea, hlEl, lang) {
      if (!hlEl) return;
      const raw = textarea.value;
      const padded = raw.endsWith("\n") ? raw + " " : raw;
      if (typeof window.hljs !== "undefined" && window.hljs.getLanguage(lang)) {
        try {
          hlEl.innerHTML = window.hljs.highlight(padded, {
            language: lang,
            ignoreIllegals: true,
          }).value;
          return;
        } catch (_e) {}
      }
      if (lang === "erb" && typeof window.hljs !== "undefined" && window.hljs.getLanguage("xml")) {
        try {
          hlEl.innerHTML = window.hljs.highlight(padded, {
            language: "xml",
            ignoreIllegals: true,
          }).value;
          return;
        } catch (_e) {}
      }
      hlEl.textContent = padded;
    }

    function updateGutter(textarea, gutter, pre, hlEl, lang) {
      const count = (textarea.value.match(/\n/g) || []).length + 1;
      let lines = "";
      for (let i = 1; i <= count; i++) {
        lines += (i === 1 ? "" : "\n") + i;
      }
      if (gutter.textContent !== lines) {
        gutter.textContent = lines;
      }
      highlightEditor(textarea, hlEl, lang);
      syncEditorScroll(textarea, gutter, pre);
    }

    function refreshAllEditors() {
      if (disposed) return;
      updateGutter(scriptInput, scriptGutter, scriptPre, scriptHl, "ruby");
      updateGutter(templateInput, templateGutter, templatePre, templateHl, "erb");
    }

    function bindEditor(textarea, gutter, pre, hlEl, lang) {
      textarea.addEventListener("scroll", () => {
        syncEditorScroll(textarea, gutter, pre);
      });
      textarea.addEventListener("input", () => {
        updateGutter(textarea, gutter, pre, hlEl, lang);
        if (textarea === scriptInput) scheduleLiveCheck();
      });
      textarea.addEventListener("keydown", (e) => {
        if ((e.ctrlKey || e.metaKey) && e.key === "Enter") {
          e.preventDefault();
          runPlayground();
          return;
        }
        if (e.shiftKey && e.altKey && (e.key === "F" || e.key === "f")) {
          e.preventDefault();
          formatCode();
          return;
        }
        if (e.key === "Tab") {
          e.preventDefault();
          const start = textarea.selectionStart;
          const end = textarea.selectionEnd;
          const val = textarea.value;
          if (start === end && !e.shiftKey) {
            textarea.value = val.slice(0, start) + "  " + val.slice(end);
            textarea.selectionStart = textarea.selectionEnd = start + 2;
          } else {
            const lineStart = val.lastIndexOf("\n", start - 1) + 1;
            const block = val.slice(lineStart, end);
            const replaced = e.shiftKey
              ? block.replace(/^ {1,2}/gm, "")
              : block.replace(/^/gm, "  ");
            textarea.value = val.slice(0, lineStart) + replaced + val.slice(end);
            textarea.selectionStart = lineStart;
            textarea.selectionEnd = lineStart + replaced.length;
          }
          updateGutter(textarea, gutter, pre, hlEl, lang);
          if (textarea === scriptInput) scheduleLiveCheck();
        }
      });
    }

    bindEditor(scriptInput, scriptGutter, scriptPre, scriptHl, "ruby");
    bindEditor(templateInput, templateGutter, templatePre, templateHl, "erb");

    // ---- Tabs ----
    function switchEditorTab(which) {
      fileTabs.forEach((btn) => {
        const active = btn.dataset.editorTab === which;
        btn.classList.toggle("is-active", active);
        btn.setAttribute("aria-selected", active ? "true" : "false");
      });
      scriptWrap.hidden = which !== "script";
      templateWrap.hidden = which !== "template";
      if (which === "template") {
        updateGutter(templateInput, templateGutter, templatePre, templateHl, "erb");
        templateInput.focus();
      } else {
        updateGutter(scriptInput, scriptGutter, scriptPre, scriptHl, "ruby");
      }
    }

    function setViewEnabled(enabled, switchTab) {
      viewEnabled = enabled;
      viewFileTab.hidden = !enabled;
      previewTab.hidden = !enabled;
      toggleViewBtn.classList.toggle("is-active", enabled);
      toggleViewBtn.textContent = enabled ? "View (.html.slv) ✓" : "+ View (.html.slv)";
      if (!enabled) {
        switchEditorTab("script");
        if (!panelPreview.hidden) switchOutTab("console");
      } else if (switchTab) {
        switchEditorTab("template");
      }
    }

    function switchOutTab(which) {
      outTabs.forEach((btn) => {
        const active = btn.dataset.outTab === which;
        btn.classList.toggle("is-active", active);
        btn.setAttribute("aria-selected", active ? "true" : "false");
      });
      panelConsole.hidden = which !== "console";
      panelDiag.hidden = which !== "diagnostics";
      panelPreview.hidden = which !== "preview";
    }

    fileTabs.forEach((btn) => {
      btn.addEventListener("click", () => switchEditorTab(btn.dataset.editorTab));
    });
    outTabs.forEach((btn) => {
      btn.addEventListener("click", () => switchOutTab(btn.dataset.outTab));
    });
    toggleViewBtn.addEventListener("click", () => {
      if (!viewEnabled && !templateInput.value.trim()) {
        templateInput.value = "<div style=\"font-family: system-ui; padding: 20px;\">\n  <h2>Hello from Soli .html.slv!</h2>\n  <p>Time: <%= DateTime.now() %></p>\n</div>\n";
      }
      setViewEnabled(!viewEnabled, !viewEnabled);
    });

    toggleRawHtmlBtn.addEventListener("click", () => {
      showingRawHtml = !showingRawHtml;
      previewFrame.hidden = showingRawHtml;
      previewSource.hidden = !showingRawHtml;
      toggleRawHtmlBtn.textContent = showingRawHtml ? "View Sandboxed Preview" : "View HTML source";
    });

    // ---- URL Hash State (preserves nav.js history.state!) ----
    function encodeState(obj) {
      const bytes = new TextEncoder().encode(JSON.stringify(obj));
      let bin = "";
      for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
      return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
    }

    function decodeState(b64) {
      const norm = b64.replace(/-/g, "+").replace(/_/g, "/");
      const bin = atob(norm);
      const bytes = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
      return JSON.parse(new TextDecoder().decode(bytes));
    }

    function loadInitialCode() {
      const hash = window.location.hash || "";
      if (hash.startsWith("#code=")) {
        try {
          const data = decodeState(hash.slice(6));
          if (data && typeof data.s === "string") {
            scriptInput.value = data.s;
            templateInput.value = typeof data.t === "string" ? data.t : "";
            setViewEnabled(Boolean(data.t && data.t.trim()), false);
            refreshAllEditors();
            return;
          }
        } catch (_e) {}
      }
      applyPreset(presetSelect.value || "tour", false);
    }

    function applyPreset(key, autoRun) {
      const preset = PRESETS[key] || PRESETS.tour;
      scriptInput.value = preset.script;
      templateInput.value = preset.template || "";
      // The previous example's render is not this one's.
      previewFrame.srcdoc = "";
      previewSource.textContent = "";
      setViewEnabled(Boolean(preset.template), false);
      switchEditorTab("script");
      refreshAllEditors();
      if (history.replaceState && window.location.hash.startsWith("#code=")) {
        // Keep `history.state` intact so `/__soli/nav.js` popstate continues working
        history.replaceState(history.state, "", window.location.pathname + window.location.search);
      }
      if (autoRun) {
        runPlayground();
      }
    }

    presetSelect.addEventListener("change", () => {
      applyPreset(presetSelect.value, true);
    });

    shareBtn.addEventListener("click", () => {
      const payload = { s: scriptInput.value };
      if (viewEnabled && templateInput.value.trim()) {
        payload.t = templateInput.value;
      }
      const hash = "#code=" + encodeState(payload);
      if (history.replaceState) {
        history.replaceState(history.state, "", window.location.pathname + window.location.search + hash);
      }
      const url = window.location.origin + window.location.pathname + window.location.search + hash;
      if (navigator.clipboard) {
        navigator.clipboard.writeText(url).then(() => {
          const prev = shareBtn.textContent;
          shareBtn.textContent = "Link copied!";
          setTimeout(() => { if (!disposed) shareBtn.textContent = prev; }, 1600);
        });
      }
    });

    clearBtn.addEventListener("click", () => {
      consoleOut.innerHTML = '<span class="pg-muted">Console cleared. Press Run (Ctrl+Enter) to execute.</span>';
      timingEl.textContent = "";
    });

    // ---- Sandboxed Worker Lifecycle ----
    function setStatus(state, label) {
      if (disposed) return;
      statusDot.className = "pg-dot" + (state ? " is-" + state : "");
      statusText.textContent = label;
    }

    function spawnSandboxedWorker(mod) {
      if (disposed) return;
      if (worker) {
        try { worker.terminate(); } catch (_e) {}
        worker = null;
      }
      workerReady = false;
      runBtn.disabled = true;

      worker = new Worker(cfg.workerUrl, { type: "module" });
      worker.onmessage = handleWorkerMessage;
      worker.onerror = (err) => {
        if (disposed) return;
        setStatus("error", "Worker error");
        renderErrorOutput("Worker error: " + (err?.message || "unknown error"));
        finishRunUI();
      };

      const initId = ++reqSeq;
      worker.postMessage({ id: initId, cmd: "init", module: mod });
    }

    function handleWorkerMessage(event) {
      if (disposed) return;
      const msg = event.data || {};
      if (msg.type === "ready") {
        workerReady = true;
        soliVersion = msg.version || "";
        setStatus("ready", "Soli v" + soliVersion + " \u00b7 Wasm VM ready");
        runBtn.disabled = false;
        if (!initialAutoRunDone || rerunQueued) {
          initialAutoRunDone = true;
          rerunQueued = false;
          runPlayground();
        }
        return;
      }

      if (msg.type === "init_error") {
        setStatus("error", "Wasm init failed");
        renderErrorOutput("Failed to initialize Soli Wasm VM:\n" + msg.error);
        return;
      }

      const cb = pending.get(msg.id);
      if (cb) {
        pending.delete(msg.id);
        cb(msg);
      }
    }

    function finishRunUI() {
      if (watchdogTimer) {
        clearTimeout(watchdogTimer);
        watchdogTimer = null;
      }
      activeRunId = null;
      if (disposed) return;
      stopBtn.hidden = true;
      runBtn.disabled = !workerReady;
      if (workerReady) {
        setStatus("ready", "Soli v" + soliVersion + " \u00b7 Wasm VM ready");
      }
      // After the finished run's result is shown (this runs inside its handler).
      if (rerunQueued) {
        setTimeout(() => {
          if (!disposed && rerunQueued && activeRunId === null) {
            rerunQueued = false;
            runPlayground();
          }
        }, 0);
      }
    }

    function terminateRun(reason) {
      pending.clear();
      finishRunUI();
      if (disposed) return;
      renderErrorOutput(reason);
      setStatus("busy", "Respawning clean Wasm Worker\u2026");
      if (compiledWasmModule) {
        spawnSandboxedWorker(compiledWasmModule);
      }
    }

    stopBtn.addEventListener("click", () => {
      terminateRun("Execution stopped by user (Web Worker terminated and reset).");
    });

    // ---- Rendering Output & Diagnostics ----
    function escapeHtml(s) {
      return String(s)
        .replace(/&/g, "&amp;")
        .replace(/</g, "&lt;")
        .replace(/>/g, "&gt;");
    }

    function renderErrorOutput(errText, stdoutText) {
      if (disposed) return;
      let html = "";
      if (stdoutText) {
        html += escapeHtml(stdoutText);
      }
      html += '<span class="pg-err-block">' + escapeHtml(errText) + "</span>";
      consoleOut.innerHTML = html;
    }

    function jumpToLine(line) {
      switchEditorTab("script");
      const lines = scriptInput.value.split("\n");
      let pos = 0;
      for (let i = 0; i < Math.max(0, line - 1) && i < lines.length; i++) {
        pos += lines[i].length + 1;
      }
      scriptInput.focus();
      scriptInput.setSelectionRange(pos, pos + (lines[line - 1]?.length || 0));
      const lineHeight = 22.8;
      scriptInput.scrollTop = Math.max(0, (line - 4) * lineHeight);
    }

    function renderDiagnostics(diags) {
      if (disposed) return;
      const list = Array.isArray(diags) ? diags : [];
      if (list.length === 0) {
        diagBadge.hidden = true;
        diagBadge.classList.remove("has-error");
        diagList.innerHTML = '<div class="pg-empty">\u2713 Zero type errors or lint warnings (<code>soli check</code> + <code>soli lint</code> clean).</div>';
        return;
      }

      const hasError = list.some((d) => d.severity === "error");
      diagBadge.hidden = false;
      diagBadge.textContent = String(list.length);
      diagBadge.classList.toggle("has-error", hasError);

      diagList.innerHTML = list
        .map((d, idx) => {
          const isErr = d.severity === "error";
          const tag = (d.kind === "lint" ? "soli lint" : d.kind === "type" ? "soli check" : "runtime") +
            (d.code ? " \u00b7 " + d.code : "");
          return (
            '<div class="pg-diag-item' + (isErr ? " is-error" : "") + '" data-diag-line="' + (d.line || 1) + '" data-diag-idx="' + idx + '">' +
              '<div class="pg-diag-head">' +
                '<span class="pg-diag-tag">' + escapeHtml(tag) + "</span>" +
                '<span class="pg-diag-loc">main.sl:' + (d.line || 1) + ":" + (d.column || 1) + "</span>" +
              "</div>" +
              '<pre class="pg-diag-frame">' + escapeHtml(d.frame || d.message || "") + "</pre>" +
            "</div>"
          );
        })
        .join("");

      diagList.querySelectorAll(".pg-diag-item").forEach((el) => {
        el.addEventListener("click", () => {
          const line = Number(el.getAttribute("data-diag-line") || "1");
          jumpToLine(line);
        });
      });
    }

    // ---- Actions: Run, Format, Live Check ----
    function runPlayground() {
      if (disposed) return;
      if (!worker || !workerReady || activeRunId !== null) {
        rerunQueued = true;
        return;
      }
      rerunQueued = false;

      const id = ++reqSeq;
      activeRunId = id;
      runBtn.disabled = true;
      stopBtn.hidden = false;
      setStatus("busy", "Running on Bytecode VM\u2026");

      watchdogTimer = setTimeout(() => {
        if (activeRunId === id) {
          terminateRun(
            "TimeoutError: execution exceeded " +
              (WATCHDOG_MS / 1000).toFixed(1) +
              "s limit (infinite loop protection). Web Worker terminated and reset."
          );
        }
      }, WATCHDOG_MS);

      pending.set(id, (msg) => {
        finishRunUI();
        if (disposed) return;
        // Superseded: the run queued after it shows its own result.
        if (rerunQueued) return;
        if (msg.type === "error") {
          renderErrorOutput(msg.error);
          return;
        }
        const res = msg.result || {};
        timingEl.textContent = typeof res.elapsed_ms === "number"
          ? res.elapsed_ms.toFixed(2) + " ms"
          : "";

        renderDiagnostics(res.diagnostics || []);

        let outText = res.stdout || "";
        if (Array.isArray(res.logs) && res.logs.length > 0) {
          const extra = res.logs.map((l) => l.text).join("\n");
          outText = outText ? outText + "\n" + extra : extra;
        }
        if (res.stdout_truncated) {
          outText += "\n\n[stdout truncated at 256 KiB sandbox cap]";
        }

        if (!res.ok) {
          renderErrorOutput(res.error || "Execution failed", outText);
          if (!panelPreview.hidden) switchOutTab("console");
          return;
        }

        if (outText) {
          consoleOut.textContent = outText;
        } else {
          consoleOut.innerHTML = '<span class="pg-ok-banner">\u2713 Executed cleanly with no stdout output.</span>';
        }

        if (typeof res.rendered_html === "string") {
          previewFrame.srcdoc = res.rendered_html;
          previewSource.textContent = res.rendered_html;
          if (viewEnabled) {
            switchOutTab("preview");
          }
        } else if (presetSelect.value === "guardrails" && (res.diagnostics || []).length > 0) {
          switchOutTab("diagnostics");
        } else if (!panelPreview.hidden && !viewEnabled) {
          switchOutTab("console");
        }
      });

      worker.postMessage({
        id,
        cmd: "run",
        source: scriptInput.value,
        template: viewEnabled ? templateInput.value : "",
        enforceTypes: enforceTypesInput.checked,
      });
    }

    function formatCode() {
      if (disposed || !worker || !workerReady || activeRunId !== null) return;
      const id = ++reqSeq;
      pending.set(id, (msg) => {
        if (disposed) return;
        if (msg.type === "format_result" && msg.result?.ok && typeof msg.result.code === "string") {
          scriptInput.value = msg.result.code;
          updateGutter(scriptInput, scriptGutter, scriptPre, scriptHl, "ruby");
          scheduleLiveCheck();
        } else if (msg.result?.error) {
          renderErrorOutput("soli fmt: " + msg.result.error);
          switchOutTab("console");
        }
      });
      worker.postMessage({ id, cmd: "format", source: scriptInput.value });
    }

    function scheduleLiveCheck() {
      if (checkDebounce) clearTimeout(checkDebounce);
      checkDebounce = setTimeout(() => {
        if (disposed || !worker || !workerReady || activeRunId !== null) return;
        const id = ++reqSeq;
        pending.set(id, (msg) => {
          if (disposed) return;
          if (msg.type === "check_result" && msg.result) {
            renderDiagnostics(msg.result.diagnostics || []);
          }
        });
        worker.postMessage({ id, cmd: "check", source: scriptInput.value });
      }, 420);
    }

    runBtn.addEventListener("click", runPlayground);
    fmtBtn.addEventListener("click", formatCode);

    // Boot editor + syntax highlighting + Wasm Worker
    loadInitialCode();
    ensureHighlightJs(refreshAllEditors);

    compileWasmOnce(cfg.wasmUrl)
      .then((mod) => {
        if (!disposed) spawnSandboxedWorker(mod);
      })
      .catch((err) => {
        if (disposed) return;
        setStatus("error", "Wasm load failed");
        renderErrorOutput(
          "Could not load the WebAssembly runtime (" +
            cfg.wasmUrl +
            "):\n" +
            String(err?.message || err)
        );
      });

    // Teardown called automatically on `soli:load` when navigating away
    return function unmount() {
      disposed = true;
      pending.clear();
      if (watchdogTimer) { clearTimeout(watchdogTimer); watchdogTimer = null; }
      if (checkDebounce) { clearTimeout(checkDebounce); checkDebounce = null; }
      if (worker) {
        try { worker.terminate(); } catch (_e) {}
        worker = null;
      }
    };
  }

  function syncPlayground() {
    const nextRoot = document.querySelector(".pg-page");
    if (nextRoot === mountedRoot) return;
    if (unmountCurrent) {
      unmountCurrent();
      unmountCurrent = null;
    }
    mountedRoot = nextRoot;
    if (nextRoot) {
      unmountCurrent = mountPlayground(nextRoot);
    }
  }

  if (!window.__soliPlaygroundLifecycleBound) {
    window.__soliPlaygroundLifecycleBound = true;
    document.addEventListener("soli:load", syncPlayground);
    document.addEventListener("livereload:update", () => {
      mountedRoot = null;
      syncPlayground();
    });
  }

  syncPlayground();
})();
