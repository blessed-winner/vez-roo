(() => {
  const choices = ["system", "dark", "light"];
  const browser = globalThis.chrome;
  const media = matchMedia("(prefers-color-scheme: light)");
  let preference = localStorage.getItem("vezru-theme") || "system";
  function apply(value) {
    preference = choices.includes(value) ? value : "system";
    localStorage.setItem("vezru-theme", preference);
    document.documentElement.dataset.theme = preference === "system" ? (media.matches ? "light" : "dark") : preference;
    document.documentElement.dataset.preference = preference;
  }
  apply(preference);
  function applySize(value) {
    const choices = ["standard", "compact", "large"];
    const size = choices.includes(value) ? value : "standard";
    document.documentElement.dataset.interfaceSize = size;
    localStorage.setItem("vezru-interface-size", size);
  }
  applySize(localStorage.getItem("vezru-interface-size") || "standard");
  media.addEventListener("change", () => { if (preference === "system") apply(preference); });
  addEventListener("storage", (event) => {
    if (event.key === "vezru-theme") apply(event.newValue);
  });
  browser?.storage?.local.get("theme").then(({theme}) => { if (theme) apply(theme); }).catch(() => {});
  browser?.storage?.local.get("interfaceSize").then(({interfaceSize}) => applySize(interfaceSize)).catch(() => {});
  browser?.storage?.onChanged.addListener((changes, area) => {
    if (area === "local" && changes.theme) apply(changes.theme.newValue);
    if (area === "local" && changes.interfaceSize) applySize(changes.interfaceSize.newValue);
  });
  globalThis.vezruTheme = async (value) => {
    if (!choices.includes(value)) return;
    apply(value);
    if (browser?.storage) await browser.storage.local.set({ theme: value });
  };
  globalThis.vezruInterfaceSize = async (value) => {
    applySize(value);
    if (browser?.storage) await browser.storage.local.set({ interfaceSize: value });
  };
})();
