(() => {
  const TOKEN = /*TOKEN*/;
  const TARGET_LANG = /*LANG*/;
  const STATE_KEY = "__nea_translate_state";
  const SKIP_TAGS = new Set([
    "SCRIPT", "STYLE", "NOSCRIPT", "TEXTAREA", "CODE", "PRE",
    "SVG", "MATH", "IFRAME", "CANVAS", "VIDEO", "AUDIO", "KBD", "SAMP", "VAR"
  ]);

  let st = window[STATE_KEY];
  if (!st) {
    st = {
      active: false,
      target: TARGET_LANG,
      jobId: 0,
      originals: new Map(), // Text node -> original string
      pending: new Map(),   // batchId -> { jobId, nodes: Text[], parts: {node, lead, trail}[] }
      nextBatch: 1,
      observer: null,
      mutTimer: null,
      bar: null,
      statusEl: null,
      toggleBtn: null,
      langSel: null,
      selBox: null,
      selReqId: 0,
      inFlight: 0,
      totalNodes: 0,
      doneNodes: 0,
    };
    window[STATE_KEY] = st;
  }

  function post(payload) {
    try {
      window.chrome.webview.postMessage({ __nea_tr: TOKEN, ...payload });
    } catch (_) {}
  }

  function isSkippedNode(node) {
    let el = node.parentElement;
    if (!el) return true;
    while (el) {
      if (el.id === "nea-translate-bar" || el.id === "nea-translate-popup") return true;
      if (SKIP_TAGS.has(el.tagName)) return true;
      if (el.isContentEditable) return true;
      if (el.getAttribute && el.getAttribute("translate") === "no") return true;
      if (el.classList && el.classList.contains("notranslate")) return true;
      el = el.parentElement;
    }
    return false;
  }

  function shouldTranslateText(s) {
    const t = s.trim();
    if (!t || t.length < 2) return false;
    // Skip pure numbers / punctuation / URLs
    if (/^[\d\s.,:;!?@#$%^&*()_+\-=[\]{}|\\/<>~`'"]+$/.test(t)) return false;
    if (/^https?:\/\/\S+$/i.test(t)) return false;
    return true;
  }

  function ensureBar() {
    if (st.bar && document.contains(st.bar)) return;
    const host = document.createElement("div");
    host.id = "nea-translate-bar";
    host.style.cssText =
      "all:initial;position:fixed;top:12px;right:16px;z-index:2147483647;pointer-events:auto;";
    const shadow = host.attachShadow({ mode: "closed" });
    const dark = matchMedia("(prefers-color-scheme: dark)").matches;
    const bg = dark ? "#1f1f1f" : "#ffffff";
    const fg = dark ? "#f3f3f3" : "#171717";
    const muted = dark ? "#a3a3a3" : "#525252";
    const border = dark ? "rgba(255,255,255,0.14)" : "rgba(0,0,0,0.12)";
    const btnBg = dark ? "#2e2e2e" : "#f3f3f3";
    const btnHover = dark ? "#3d3d3d" : "#e5e5e5";

    const style = document.createElement("style");
    style.textContent = `
      .box {
        display:flex;align-items:center;gap:8px;
        font:500 12.5px/16px 'Segoe UI Variable Text','Segoe UI',system-ui,sans-serif;
        color:${fg};background:${bg};
        border:1px solid ${border};border-radius:10px;
        padding:7px 10px;
        box-shadow:0 10px 28px -6px rgba(0,0,0,0.28);
        user-select:none;
      }
      .status { color:${muted}; max-width:190px; white-space:nowrap; overflow:hidden; text-overflow:ellipsis; }
      select, button {
        font:500 12px/16px 'Segoe UI Variable Text','Segoe UI',system-ui,sans-serif;
        color:${fg};background:${btnBg};border:1px solid ${border};
        border-radius:6px;padding:4px 8px;cursor:pointer;outline:none;
      }
      button:hover, select:hover { background:${btnHover}; }
      .close { padding:4px 7px; font-weight:600; }
    `;
    const box = document.createElement("div");
    box.className = "box";

    const status = document.createElement("span");
    status.className = "status";
    status.textContent = "Çevriliyor…";

    const sel = document.createElement("select");
    const langs = [
      ["tr", "Türkçe"],
      ["en", "English"],
      ["de", "Deutsch"],
      ["fr", "Français"],
      ["es", "Español"],
      ["ru", "Русский"],
      ["ja", "日本語"],
      ["ko", "한국어"],
      ["ar", "العربية"],
    ];
    for (const [code, label] of langs) {
      const opt = document.createElement("option");
      opt.value = code;
      opt.textContent = label;
      if (code === st.target) opt.selected = true;
      sel.appendChild(opt);
    }
    sel.addEventListener("change", () => {
      st.target = sel.value;
      restorePage(false);
      startPageTranslation(st.target);
    });

    const toggle = document.createElement("button");
    toggle.textContent = "Orijinal";
    toggle.addEventListener("click", () => {
      if (st.active) {
        restorePage(false);
      } else {
        startPageTranslation(st.target);
      }
    });

    const close = document.createElement("button");
    close.className = "close";
    close.textContent = "×";
    close.title = "Kapat";
    close.addEventListener("click", () => {
      if (st.bar) st.bar.remove();
      st.bar = null;
    });

    box.append(status, sel, toggle, close);
    shadow.append(style, box);
    (document.documentElement || document.body).appendChild(host);
    st.bar = host;
    st.statusEl = status;
    st.toggleBtn = toggle;
    st.langSel = sel;
  }

  function langLabel() {
    if (st.langSel && st.langSel.selectedIndex >= 0) {
      return st.langSel.options[st.langSel.selectedIndex].text;
    }
    return st.target;
  }

  function updateBar(text) {
    if (st.statusEl) st.statusEl.textContent = text;
    if (st.toggleBtn) st.toggleBtn.textContent = st.active ? "Orijinal" : "Çevir";
    if (st.langSel && st.langSel.value !== st.target) st.langSel.value = st.target;
  }

  function restorePage(removeBar) {
    st.active = false;
    st.jobId++;
    st.pending.clear();
    st.inFlight = 0;
    if (st.observer) {
      st.observer.disconnect();
      st.observer = null;
    }
    if (st.mutTimer) {
      clearTimeout(st.mutTimer);
      st.mutTimer = null;
    }
    for (const [node, orig] of st.originals.entries()) {
      try {
        if (node.parentNode) node.nodeValue = orig;
      } catch (_) {}
    }
    st.originals.clear();
    if (removeBar && st.bar) {
      st.bar.remove();
      st.bar = null;
    } else {
      updateBar("Orijinal sayfa");
    }
  }

  function collectTextNodes(root) {
    const out = [];
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
    let node;
    while ((node = walker.nextNode())) {
      if (st.originals.has(node)) continue;
      if (isSkippedNode(node)) continue;
      const raw = node.nodeValue;
      if (!raw || !shouldTranslateText(raw)) continue;
      out.push(node);
    }
    return out;
  }

  function dispatchNodes(nodes, lang) {
    if (!nodes.length) {
      if (st.inFlight === 0) updateBar("Çevrildi");
      return;
    }
    const MAX_CHARS = 3200;
    const MAX_ITEMS = 40;
    let batchTexts = [];
    let batchMeta = [];
    let chars = 0;

    const flush = () => {
      if (!batchTexts.length) return;
      const batchId = st.nextBatch++;
      st.pending.set(batchId, { jobId: st.jobId, meta: batchMeta });
      st.inFlight++;
      post({ kind: "batch", id: batchId, tl: lang, texts: batchTexts });
      batchTexts = [];
      batchMeta = [];
      chars = 0;
    };

    for (const node of nodes) {
      const raw = node.nodeValue || "";
      const m = raw.match(/^(\s*)([\s\S]*?)(\s*)$/);
      const lead = m ? m[1] : "";
      const core = m ? m[2] : raw;
      const trail = m ? m[3] : "";
      if (!core) continue;
      st.originals.set(node, raw);
      st.totalNodes++;
      if (batchTexts.length >= MAX_ITEMS || (chars + core.length > MAX_CHARS && batchTexts.length > 0)) {
        flush();
      }
      batchTexts.push(core);
      batchMeta.push({ node, lead, trail });
      chars += core.length;
    }
    flush();
  }

  function startPageTranslation(lang) {
    if (st.active && st.target === lang) {
      restorePage(false);
      return;
    }
    restorePage(false);
    st.active = true;
    st.target = lang;
    st.totalNodes = 0;
    st.doneNodes = 0;
    ensureBar();
    updateBar("Çevriliyor…");

    const nodes = collectTextNodes(document.body || document.documentElement);
    dispatchNodes(nodes, lang);

    // Watch dynamically loaded content (infinite scroll, SPA navigation, comments)
    let queued = new Set();
    st.observer = new MutationObserver((mutations) => {
      if (!st.active) return;
      for (const mut of mutations) {
        for (const added of mut.addedNodes) {
          if (added.nodeType === Node.TEXT_NODE) {
            if (!st.originals.has(added) && !isSkippedNode(added) && shouldTranslateText(added.nodeValue || "")) {
              queued.add(added);
            }
          } else if (added.nodeType === Node.ELEMENT_NODE) {
            if (added.id === "nea-translate-bar" || added.id === "nea-translate-popup") continue;
            for (const tn of collectTextNodes(added)) queued.add(tn);
          }
        }
      }
      if (queued.size > 0 && !st.mutTimer) {
        st.mutTimer = setTimeout(() => {
          st.mutTimer = null;
          if (!st.active) { queued.clear(); return; }
          const list = Array.from(queued);
          queued.clear();
          dispatchNodes(list, st.target);
        }, 350);
      }
    });
    if (document.body) {
      st.observer.observe(document.body, { childList: true, subtree: true });
    }
  }

  function showSelectionPopup(title, bodyText) {
    if (st.selBox) {
      st.selBox.remove();
      st.selBox = null;
    }
    const host = document.createElement("div");
    host.id = "nea-translate-popup";
    host.style.cssText =
      "all:initial;position:fixed;bottom:20px;right:20px;z-index:2147483647;pointer-events:auto;";
    const shadow = host.attachShadow({ mode: "closed" });
    const dark = matchMedia("(prefers-color-scheme: dark)").matches;
    const bg = dark ? "#1f1f1f" : "#ffffff";
    const fg = dark ? "#f3f3f3" : "#171717";
    const muted = dark ? "#a3a3a3" : "#525252";
    const border = dark ? "rgba(255,255,255,0.14)" : "rgba(0,0,0,0.12)";
    const btnBg = dark ? "#2e2e2e" : "#f3f3f3";

    const style = document.createElement("style");
    style.textContent = `
      .card {
        width:min(420px, 88vw); max-height:45vh; display:flex; flex-direction:column;
        font:400 13.5px/1.45 'Segoe UI Variable Text','Segoe UI',system-ui,sans-serif;
        color:${fg};background:${bg};border:1px solid ${border};border-radius:12px;
        box-shadow:0 14px 36px -6px rgba(0,0,0,0.34);overflow:hidden;
      }
      .hdr {
        display:flex;align-items:center;justify-content:space-between;gap:8px;
        padding:8px 12px;border-bottom:1px solid ${border};font-weight:600;font-size:12.5px;color:${muted};
      }
      .body { padding:12px;overflow-y:auto;white-space:pre-wrap;word-break:break-word;user-select:text; }
      .acts { display:flex;gap:6px; }
      button {
        font:500 12px/15px 'Segoe UI Variable Text','Segoe UI',system-ui,sans-serif;
        color:${fg};background:${btnBg};border:1px solid ${border};
        border-radius:6px;padding:3px 8px;cursor:pointer;
      }
    `;
    const card = document.createElement("div");
    card.className = "card";
    const hdr = document.createElement("div");
    hdr.className = "hdr";
    const lbl = document.createElement("span");
    lbl.textContent = title;
    const acts = document.createElement("div");
    acts.className = "acts";
    const copyBtn = document.createElement("button");
    copyBtn.textContent = "Kopyala";
    copyBtn.addEventListener("click", () => {
      try { navigator.clipboard.writeText(bodyText); copyBtn.textContent = "Kopyalandı"; } catch (_) {}
    });
    const closeBtn = document.createElement("button");
    closeBtn.textContent = "×";
    closeBtn.addEventListener("click", () => {
      host.remove();
      if (st.selBox === host) st.selBox = null;
    });
    acts.append(copyBtn, closeBtn);
    hdr.append(lbl, acts);
    const body = document.createElement("div");
    body.className = "body";
    body.textContent = bodyText;
    card.append(hdr, body);
    shadow.append(style, card);
    (document.documentElement || document.body).appendChild(host);
    st.selBox = host;
  }

  window.__neaTranslateApplyBatch = (batchId, translated, error) => {
    const entry = st.pending.get(batchId);
    if (!entry) return;
    st.pending.delete(batchId);
    st.inFlight = Math.max(0, st.inFlight - 1);
    if (entry.jobId !== st.jobId || !st.active) return;
    if (error) {
      updateBar("Çeviri hatası");
      return;
    }
    const meta = entry.meta;
    for (let i = 0; i < meta.length && i < translated.length; i++) {
      const m = meta[i];
      if (m.node && m.node.parentNode) {
        try {
          m.node.nodeValue = m.lead + translated[i] + m.trail;
        } catch (_) {}
      }
      st.doneNodes++;
    }
    if (st.inFlight === 0) {
      updateBar(`Çevrildi (${langLabel()})`);
    } else {
      updateBar(`Çevriliyor… (${st.doneNodes}/${st.totalNodes})`);
    }
  };

  window.__neaTranslateShowSelection = (reqId, translated, error) => {
    if (reqId !== st.selReqId) return;
    if (error) {
      showSelectionPopup("Çeviri başarısız", error);
    } else {
      showSelectionPopup("Çeviri (Türkçe)", translated);
    }
  };

  window.__neaTranslatePage = (lang) => startPageTranslation(lang || TARGET_LANG);
  window.__neaTranslateRestore = () => restorePage(true);
  window.__neaTranslateSelection = (text, lang) => {
    const clean = (text || "").trim();
    if (!clean) return;
    st.selReqId++;
    showSelectionPopup("Çevriliyor…", clean);
    post({ kind: "selection", id: st.selReqId, tl: lang || TARGET_LANG, text: clean });
  };

  /*ACTION*/
})();
