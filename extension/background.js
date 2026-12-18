const NATIVE_HOST = "com.mtd.downloader";
const DEFAULTS = { autoTakeover: true, sendCookies: true };
const restoring = new Set();

function sendNative(message) {
  return new Promise((resolve) => {
    chrome.runtime.sendNativeMessage(NATIVE_HOST, message, (response) => {
      const error = chrome.runtime.lastError;
      if (error) {
        resolve({ ok: false, error: "无法连接 MTD。请确认桌面版已启动。" });
        return;
      }
      resolve(response || { ok: false, error: "MTD 没有返回结果。" });
    });
  });
}

async function getConfig() {
  return chrome.storage.local.get(DEFAULTS);
}

async function cookieHeader(url, enabled) {
  if (!enabled) return "";
  try {
    const cookies = await chrome.cookies.getAll({ url });
    return cookies
      .map((cookie) => `${cookie.name}=${cookie.value}`)
      .join("; ");
  } catch (_) {
    return "";
  }
}

async function flashBadge(text, color) {
  await chrome.action.setBadgeBackgroundColor({ color });
  await chrome.action.setBadgeText({ text });
  setTimeout(() => chrome.action.setBadgeText({ text: "" }), 3200);
}

async function captureUrl(url, referrer = "", config = null) {
  if (!/^https?:\/\//i.test(url)) {
    return { ok: false, error: "只能下载 HTTP 或 HTTPS 链接。" };
  }
  const cfg = config || (await getConfig());
  const response = await sendNative({
    type: "capture",
    url,
    referrer,
    cookies: await cookieHeader(url, cfg.sendCookies),
    userAgent: navigator.userAgent,
  });
  if (response.ok) {
    await flashBadge("✓", "#107c10");
  } else {
    await flashBadge("!", "#c42b1c");
  }
  return response;
}

chrome.runtime.onInstalled.addListener(() => {
  chrome.contextMenus.removeAll(() => {
    chrome.contextMenus.create({
      id: "mtd-link",
      title: "使用 MTD 下载链接",
      contexts: ["link"],
    });
    chrome.contextMenus.create({
      id: "mtd-media",
      title: "使用 MTD 下载此媒体",
      contexts: ["image", "video", "audio"],
    });
  });
});

chrome.contextMenus.onClicked.addListener(async (info) => {
  if (info.menuItemId !== "mtd-link" && info.menuItemId !== "mtd-media") return;
  const url = info.linkUrl || info.srcUrl;
  if (url) await captureUrl(url, info.pageUrl || "");
});

chrome.downloads.onCreated.addListener(async (item) => {
  if (restoring.has(item.url)) {
    restoring.delete(item.url);
    return;
  }
  if (!/^https?:\/\//i.test(item.url)) return;
  const cfg = await getConfig();
  if (!cfg.autoTakeover) return;
  const ping = await sendNative({ type: "ping" });
  if (!ping.ok) return;
  try {
    await chrome.downloads.cancel(item.id);
  } catch (_) {
    return;
  }
  const captured = await captureUrl(item.url, item.referrer || "", cfg);
  if (!captured.ok) {
    restoring.add(item.url);
    const name = (item.filename || "").split(/[\\/]/).pop() || undefined;
    await chrome.downloads.download({
      url: item.url,
      filename: name,
      conflictAction: "uniquify",
      saveAs: false,
    });
  }
});

chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
  if (message?.type === "capture-url") {
    captureUrl(message.url, message.referrer || "")
      .then(sendResponse)
      .catch((error) => sendResponse({ ok: false, error: String(error) }));
    return true;
  }
  if (message?.type === "native-status") {
    sendNative({ type: "ping" }).then(sendResponse);
    return true;
  }
  return false;
});
