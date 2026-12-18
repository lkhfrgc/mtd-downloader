const DEFAULTS = { autoTakeover: true, sendCookies: true };

async function ping() {
  return chrome.runtime.sendMessage({ type: "native-status" });
}

async function refreshStatus() {
  const status = await ping();
  const dot = document.getElementById("statusDot");
  const text = document.getElementById("statusText");
  dot.classList.toggle("online", Boolean(status.ok));
  text.textContent = status.ok
    ? `已连接 MTD ${status.version || ""}`.trim()
    : status.error || "无法连接 MTD";
}

async function init() {
  const cfg = await chrome.storage.local.get(DEFAULTS);
  document.getElementById("autoTakeover").checked = Boolean(cfg.autoTakeover);
  document.getElementById("sendCookies").checked = Boolean(cfg.sendCookies);
  await refreshStatus();
  for (const id of ["autoTakeover", "sendCookies"]) {
    document.getElementById(id).addEventListener("change", async (event) => {
      await chrome.storage.local.set({ [id]: event.target.checked });
    });
  }
  document.getElementById("downloadPage").addEventListener("click", async () => {
    const feedback = document.getElementById("feedback");
    feedback.textContent = "";
    const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
    if (!tab?.url) {
      feedback.textContent = "没有可用的当前页面。";
      return;
    }
    if (!/^https?:\/\//i.test(tab.url)) {
      feedback.textContent = "当前页面不是 HTTP/HTTPS 链接。";
      return;
    }
    const result = await chrome.runtime.sendMessage({
      type: "capture-url",
      url: tab.url,
      referrer: tab.url,
    });
    feedback.textContent = result.ok
      ? "已加入 MTD 队列。"
      : result.error || "加入队列失败。";
    await refreshStatus();
  });
}

init().catch((error) => {
  document.getElementById("statusText").textContent = String(error);
});
