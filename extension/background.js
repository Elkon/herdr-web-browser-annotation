// Talks only to the native host registered for this extension's pinned ID;
// web pages cannot reach it, so a page cannot push prompts into an agent.
const HOST = "dev.herdr.browser";
const MENUS = [
  ["selection", "Send selection to herdr agent", ["selection"]],
  ["page", "Send page to herdr agent", ["page"]],
  ["link", "Send link to herdr agent", ["link"]],
  ["screenshot", "Send screenshot to herdr agent", ["page", "selection", "link", "image"]],
  ["annotate", "Annotate elements for herdr agent…", ["page", "selection", "link", "image"]],
];

chrome.contextMenus.removeAll(() => {
  for (const [id, title, contexts] of MENUS) chrome.contextMenus.create({ id, title, contexts });
});

async function grab(kind, tab, info) {
  if (kind === "screenshot") {
    return { data_url: await chrome.tabs.captureVisibleTab(tab.windowId, { format: "png" }) };
  }
  if (kind === "link") return { text: info.linkUrl };
  const [{ result }] = await chrome.scripting.executeScript({
    target: { tabId: tab.id },
    func: (k) => (k === "selection" ? String(getSelection()) : document.body.innerText),
    args: [kind],
  });
  return { text: result };
}

function badge(tabId, ok, error) {
  chrome.action.setBadgeBackgroundColor({ tabId, color: ok ? "#1a7f37" : "#cf222e" });
  chrome.action.setBadgeText({ tabId, text: ok ? "✓" : "✗" });
  chrome.action.setTitle({ tabId, title: ok ? "Sent to herdr agent" : `herdr-web-browser: ${error}` });
  setTimeout(() => chrome.action.setBadgeText({ tabId, text: "" }), 4000);
}

async function send(kind, tab, info = {}) {
  try {
    const msg = { kind, url: tab.url, title: tab.title, ...(await grab(kind, tab, info)) };
    const res = await chrome.runtime.sendNativeMessage(HOST, msg);
    badge(tab.id, res?.ok, res?.error);
  } catch (e) {
    badge(tab.id, false, e?.message ?? String(e));
  }
}

// Annotate mode: annotate.js runs in this extension's isolated world and messages back
// when the user presses Send; then the tab is captured with its numbered markers.
async function annotate(tab) {
  try {
    await chrome.scripting.executeScript({ target: { tabId: tab.id }, files: ["annotate.js"] });
  } catch (e) {
    badge(tab.id, false, e?.message ?? String(e));
  }
}

chrome.runtime.onMessage.addListener((msg, sender) => {
  const v = msg?.herdrAnnotate;
  if (!v || sender.id !== chrome.runtime.id || !sender.tab || v.cancelled) return;
  const tab = sender.tab;
  (async () => {
    let data_url;
    try {
      await new Promise((r) => setTimeout(r, 150)); // let the page repaint without the toolbar
      data_url = await chrome.tabs.captureVisibleTab(tab.windowId, { format: "png" });
    } catch {}
    try {
      await chrome.scripting.executeScript({ target: { tabId: tab.id }, func: () => globalThis.__hbAnn && globalThis.__hbAnn.cleanup() });
    } catch {}
    try {
      const res = await chrome.runtime.sendNativeMessage(HOST, { kind: "annotations", url: v.url, title: v.title, annotation: v, data_url });
      badge(tab.id, res?.ok, res?.error);
    } catch (e) {
      badge(tab.id, false, e?.message ?? String(e));
    }
  })();
});

chrome.commands.onCommand.addListener((command, tab) => {
  if (command === "annotate" && tab) annotate(tab);
});

chrome.contextMenus.onClicked.addListener((info, tab) =>
  info.menuItemId === "annotate" ? annotate(tab) : send(info.menuItemId, tab, info));
chrome.action.onClicked.addListener((tab) => send("page", tab));
