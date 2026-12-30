// Floating button on pages that can be played: albums, songs, playlists, stations, library playlists and albums.
const PLAYABLE = /^\/[a-z]{2}\/(album|song|playlist|station)\/|^\/([a-z]{2}\/)?library\/(playlist|album)s?\/[pl]\./;

function handOver(url) {
  dispatchEvent(new Event('armin-pause'));
  location.href = url.replace(/^https:/, 'armin:');
}

const button = document.createElement('button');
button.textContent = '▶ Play in Armin';
button.style.cssText = 'position:fixed;right:20px;bottom:90px;z-index:2147483647;padding:10px 16px;border:0;border-radius:20px;background:#fa2d48;color:#fff;font:600 13px system-ui;cursor:pointer;box-shadow:0 2px 10px rgba(0,0,0,.35)';
button.onclick = () => handOver(location.href);

// The site changes pages without reloading, so keep the button in step with the address.
function update() {
  const show = PLAYABLE.test(location.pathname);
  if (show && !button.isConnected) document.body.append(button);
  if (!show && button.isConnected) button.remove();
}
update();
setInterval(update, 1000);

chrome.runtime.onMessage.addListener((msg, _sender, reply) => { handOver(msg.play); reply(true); });
