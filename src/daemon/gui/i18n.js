"use strict";

// Shared bilingual runtime for the Peerly desktop window (`zh` / `en`).
// Every module reads language from `peerlyI18n` when loaded, and falls back to `zh` in bare unit-test sandboxes.
(function (root) {
  const BRAND = "Starling";

  function detectInitialLang() {
    const nav = typeof navigator !== "undefined" ? navigator.language || "" : "";
    return nav.toLowerCase().startsWith("zh") ? "zh" : "en";
  }

  let current = detectInitialLang();
  const listeners = new Set();

  function normalize(value) {
    const lower = String(value ?? "").trim().toLowerCase();
    if (lower.startsWith("en")) return "en";
    if (lower.startsWith("zh")) return "zh";
    return detectInitialLang();
  }

  function applyStaticDom() {
    if (typeof document === "undefined") return;
    const isEn = current === "en";
    document.documentElement.lang = isEn ? "en" : "zh-CN";
    document.documentElement.dataset.lang = current;
    for (const el of document.querySelectorAll("[data-i18n-en]")) {
      if (!el.dataset.i18nZh) el.dataset.i18nZh = el.textContent;
      el.textContent = isEn ? el.dataset.i18nEn : el.dataset.i18nZh;
    }
    for (const el of document.querySelectorAll("[data-i18n-aria-en]")) {
      if (!el.dataset.i18nAriaZh) el.dataset.i18nAriaZh = el.getAttribute("aria-label") || "";
      el.setAttribute("aria-label", isEn ? el.dataset.i18nAriaEn : el.dataset.i18nAriaZh);
    }
    for (const el of document.querySelectorAll("[data-i18n-placeholder-en]")) {
      if (!el.dataset.i18nPlaceholderZh) {
        el.dataset.i18nPlaceholderZh = el.getAttribute("placeholder") || "";
      }
      el.setAttribute(
        "placeholder",
        isEn ? el.dataset.i18nPlaceholderEn : el.dataset.i18nPlaceholderZh,
      );
    }
    for (const el of document.querySelectorAll("[data-i18n-title-en]")) {
      if (!el.dataset.i18nTitleZh) el.dataset.i18nTitleZh = el.getAttribute("title") || "";
      el.setAttribute("title", isEn ? el.dataset.i18nTitleEn : el.dataset.i18nTitleZh);
    }
    for (const el of document.querySelectorAll("[data-i18n-alt-en]")) {
      if (!el.dataset.i18nAltZh) el.dataset.i18nAltZh = el.getAttribute("alt") || "";
      el.setAttribute("alt", isEn ? el.dataset.i18nAltEn : el.dataset.i18nAltZh);
    }
  }

  const api = {
    brand() {
      return BRAND;
    },
    lang() {
      return current;
    },
    isEn() {
      return current === "en";
    },
    t(zh, en) {
      return current === "en" ? en : zh;
    },
    setLang(next) {
      const normalized = normalize(next);
      const changed = normalized !== current;
      current = normalized;
      if (changed) {
        applyStaticDom();
        for (const fn of listeners) {
          try {
            fn(current);
          } catch {}
        }
      }
      return current;
    },
    applyStaticDom,
    onChange(fn) {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
  };

  root.PEERLY_BRAND = BRAND;
  root.peerlyI18n = api;
  root.peerlyT = (zh, en) => api.t(zh, en);
  if (typeof document !== "undefined") {
    applyStaticDom();
  }
})(typeof globalThis !== "undefined" ? globalThis : window);
