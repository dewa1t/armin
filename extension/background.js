// Right-click menu: on Apple Music links anywhere, and on Apple Music pages.
chrome.runtime.onInstalled.addListener(() => {
  chrome.contextMenus.create({ id: 'link', title: 'Play in Armin', contexts: ['link'], targetUrlPatterns: ['https://music.apple.com/*'] });
  chrome.contextMenus.create({ id: 'page', title: 'Play this page in Armin', contexts: ['page'], documentUrlPatterns: ['https://music.apple.com/*'] });
});

chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  const url = info.menuItemId === 'link' ? info.linkUrl : info.pageUrl;
  try { await chrome.tabs.sendMessage(tab.id, { play: url }); }                       // on music.apple.com: also pauses the tab
  catch { chrome.tabs.update(tab.id, { url: url.replace(/^https:/, 'armin:') }); } // any other site
});
