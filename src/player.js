// Runs inside Apple's embed page. Everything that depends on Apple's site lives here.
(() => {
  if (location.host !== 'embed.music.apple.com' || window.__armin) return;
  const CFG = __CONFIG__;
  const send = o => window.ipc.postMessage(JSON.stringify(o));
  const log = (event, extra) => send({ t: 'log', event, ...extra });
  send({ t: 'hello' }); // tells the tray that Apple's page answered
  const wait = ms => new Promise(r => setTimeout(r, ms));
  const STATES = ['none', 'loading', 'playing', 'paused', 'stopped', 'ended', 'seeking', '', 'waiting', 'stalled', 'completed'];
  const pageCountry = location.pathname.split('/')[1];
  const PLAY_LIMIT = 45000;
  let mk, ui = {}, seq = 0, wanted = null, waitingForSignIn = false, hasDrm = false, setReady;
  const ready = new Promise(r => { setReady = r; });

  // Tells the user why music can't play. The wording is in main.rs. `fatal` closes the player.
  const told = new Set();
  function trouble(kind, detail, fatal = false) {
    if (told.has(kind)) return;
    told.add(kind);
    send({ t: 'trouble', kind, fatal, detail: String(detail?.message || detail).slice(0, 200) });
  }

  // If Apple's page and scripts still load but the player doesn't work, Apple has changed something.
  // If they don't load, it is the connection or Apple's servers.
  async function diagnose() {
    try {
      const urls = [location.href, ...[...document.scripts].map(s => s.src).filter(Boolean)];
      const [page] = await Promise.all(urls.map(u => fetch(u, { mode: 'no-cors', cache: 'no-store', signal: AbortSignal.timeout(10000) })));
      return page.status >= 500 || page.status === 429 ? 'down' : 'changed';
    } catch { return 'offline'; }
  }

  // The parts of Apple's player that Armin cannot work without.
  function missingParts() {
    const calls = ['setQueue', 'play', 'pause', 'seekToTime', 'skipToNextItem', 'skipToPreviousItem', 'authorize', 'addEventListener'];
    const values = ['playbackState', 'isAuthorized', 'nowPlayingItem', 'currentPlaybackTime', 'storefrontCountryCode'];
    return [...calls.filter(n => typeof mk[n] !== 'function'), ...values.filter(n => !(n in mk)), ...(typeof mk.api?.music === 'function' ? [] : ['api.music'])];
  }

  // One song that won't play is normal (region, removed, subscription). Several in a row, with nothing
  // playing in between, means the player itself is broken.
  const ACCOUNT = /SUBSCRIPTION|AUTHORIZATION|DEVICE_LIMIT|UPSELL|AGE_/, ORDINARY = /NOT_FOUND|UNAVAILABLE|RESTRICTED|UNSUPPORTED|GEO_BLOCK|ACCESS_DENIED/;
  let attempt = null, suspicion = 0;
  const failedLinks = new Set();
  async function playFailed(where, e) {
    fail(where, e);
    const mine = attempt;
    if (!mine) return;
    attempt = null; // one failed attempt can report more than one error
    const kind = await diagnose();
    if (kind !== 'changed') return trouble(kind, e);
    const why = [e?.name, e?.errorCode, e?.reason, e?.message || e].join(' ');
    if (ORDINARY.test(why)) { if (!failedLinks.has(mine.link)) suspicion += 2; }
    else if (!ACCOUNT.test(why)) suspicion += 3;
    failedLinks.add(mine.link);
    if (suspicion >= 6) trouble('changed', e);
  }

  // Runs every 2 seconds: notices music that never starts, and previews on a signed-in account.
  let previews = 0;
  function watch(s) {
    if (s.state === 'playing' && (s.pos > 0 || s.kind === 'live')) {
      attempt = null; suspicion = 0; failedLinks.clear();
      for (const k of ['changed', 'offline', 'down']) told.delete(k);
      previews = s.signedIn && s.kind === 'preview' ? previews + 1 : 0;
      if (previews === 4) trouble(hasDrm ? 'preview' : 'drm', 'only previews');
    } else if (s.state === 'paused') attempt = null;
    if (attempt && Date.now() - attempt.since > PLAY_LIMIT) playFailed('play', new Error('nothing started playing'));
  }

  // Full songs need a working DRM module; without one Apple falls back to previews.
  async function drm() {
    try {
      const a = await navigator.requestMediaKeySystemAccess('com.widevine.alpha', [{ initDataTypes: ['cenc'], audioCapabilities: [{ contentType: 'audio/mp4;codecs="mp4a.40.2"' }] }]);
      await a.createMediaKeys();
      return true;
    } catch { return false; }
  }

  // Apple's embed page only plays full songs when its country matches the account's.
  // Returns true once full songs are allowed; reloads in the right country if needed.
  function syncAccount() {
    if (!mk.isAuthorized) return false;
    const country = (mk.storefrontCountryCode || '').toLowerCase();
    if (!/^[a-z]{2}$/.test(country)) return false;
    if (country !== pageCountry) {
      if (sessionStorage.arminMoved === country) return false; // already tried, don't loop
      sessionStorage.arminMoved = country;
      if (wanted) sessionStorage.arminWanted = JSON.stringify(wanted);
      send({ t: 'country', country });
      location.replace(location.href.replace('/' + pageCountry + '/', '/' + country + '/'));
      return false;
    }
    if (mk.previewOnly) mk.previewOnly = false;
    return true;
  }

  // Library items need an ID; everything else can be passed as a link.
  function toQueue(link) {
    const u = new URL(link.trim());
    if (u.protocol !== 'https:' || !/^(embed\.)?music\.apple\.com$/.test(u.hostname)) throw new Error('Not an Apple Music link');
    const lib = u.pathname.match(/\/library\/(playlist|album)s?\/([pl]\.[A-Za-z0-9-]+)/);
    if (lib) return { [lib[1]]: lib[2] };
    u.pathname = u.pathname.replace(/^\/[a-z]{2}\//, '/' + pageCountry + '/');
    return { url: u.href };
  }

  async function play(req) {
    const my = ++seq;
    wanted = req;
    await ready;
    if (my !== seq) return;
    if (!mk.isAuthorized && !CFG.test) { waitingForSignIn = true; send({ t: 'signin' }); say('Sign in and your music will start.'); return; }
    attempt = { link: req.link, since: Date.now() };
    try {
      say('Loading...');
      source = '';
      const station = req.link.match(/\/(ra\.[A-Za-z0-9-]+)/);
      const q = { ...toQueue(req.link), startPlaying: true };
      if (!station && req.index > 0) q.startWith = req.index;
      for (let i = 0; i < 20 && mk.isAuthorized && !syncAccount(); i++) await wait(250);
      if (my !== seq) return;
      try { await mk.setQueue(q); }
      catch (e) { if (!station) throw e; await mk.setQueue({ station: station[1], startPlaying: true }); }
      if (my !== seq) return;
      findSource(req.link);
      if (!mk.isPlaying) await mk.play();
      if (!station && req.pos > 5) await mk.seekToTime(req.pos);
      wanted = null;
      say('');
    } catch (e) { if (my === seq) playFailed('play', e); } // otherwise something newer was picked
  }

  // Name of the playlist, album or station the music comes from.
  let source = '';
  async function findSource(link) {
    source = '';
    const mine = seq;
    try {
      const lib = link.match(/\/library\/(playlist|album)s?\/([pl]\.[A-Za-z0-9-]+)/);
      const cat = !/[?&]i=\d/.test(link) && link.match(/\/(playlist|album|station)\/(?:[^/?]+\/)?((?:pl\.|ra\.)?[A-Za-z0-9.-]+)(?:[?#]|$)/);
      if (!lib && !cat) return;
      const path = lib ? `/v1/me/library/${lib[1]}s/${lib[2]}` : `/v1/catalog/${pageCountry}/${cat[1]}s/${cat[2]}`;
      const name = (await mk.api.music(path)).data?.data?.[0]?.attributes?.name;
      if (name && mine === seq) { source = name; report(); }
    } catch (e) { log('no source name', { error: String(e?.message || e).slice(0, 120) }); }
  }

  // Playlists the user can add to, by name.
  async function loadPlaylists() {
    const found = [];
    if (!mk.isAuthorized && !CFG.test) return send({ t: 'playlists', items: found }); // signed out: clear the menu
    for (let offset = 0; offset < 1000; offset += 100) {
      const res = await mk.api.music('/v1/me/library/playlists', { limit: 100, offset }), page = res.data;
      try { const o = new URL(res.response.url).origin; if (/^https:\/\/[a-z0-9.-]+\.apple\.com$/.test(o)) apiOrigin = o; } catch {}
      for (const x of page?.data || []) if (x.attributes?.canEdit && x.attributes.name) found.push([x.id, x.attributes.name]);
      if (!page?.next) break;
    }
    found.sort((a, b) => a[1].localeCompare(b[1]));
    send({ t: 'playlists', items: found });
  }

  let apiOrigin = 'https://amp-api.music.apple.com';
  const added = new Set();
  async function addTo({ id, name }) {
    const it = mk.nowPlayingItem, pp = it?.attributes?.playParams || {};
    const tell = (ok, text) => send({ t: 'added', ok, text });
    const song = pp.catalogId || pp.id || it?.id;
    if (!it || !song || it.isLiveRadioStation || it.attributes?.isLive) return tell(false, 'There is no track to add right now');
    const title = it.attributes?.name || it.title || 'Track', key = id + ':' + song;
    if (added.has(key)) return tell(true, `"${title}" was already added to ${name}`);
    added.add(key); // set first, so a double click cannot add it twice
    try {
      const type = String(song).startsWith('i.') ? 'library-songs' : pp.kind === 'musicVideo' ? 'music-videos' : 'songs';
      // Sent directly: Apple answers with an empty reply, which its own player code reports as a failure.
      const res = await fetch(`${apiOrigin}/v1/me/library/playlists/${encodeURIComponent(id)}/tracks`, {
        method: 'POST',
        headers: { Authorization: 'Bearer ' + mk.developerToken, 'media-user-token': mk.musicUserToken || '', 'Content-Type': 'application/json' },
        body: JSON.stringify({ data: [{ id: String(song), type }] }),
      });
      if (!res.ok) throw new Error('Apple replied ' + res.status);
      tell(true, `Added "${title}" to ${name}`);
    } catch (e) {
      added.delete(key);
      log('error', { where: 'add to playlist', error: String(e?.message || e).slice(0, 200) });
      tell(false, `Could not add "${title}" to ${name}`);
    }
  }

  const COMMANDS = {
    add: addTo,
    playlists: loadPlaylists,
    toggle: () => mk.isPlaying ? mk.pause() : mk.play(),
    next: () => mk.skipToNextItem(),
    previous: () => mk.skipToPreviousItem(),
    volume: v => { mk.volume = CFG.test ? 0 : v / 100; },
    ping: () => {},
  };
  async function cmd(name, value) {
    await ready;
    try { await COMMANDS[name](value); } catch (e) { fail(name, e); }
    report();
  }

  const say = s => { if (ui.msg) ui.msg.textContent = s; };
  const fail = (where, e) => { const m = String(e?.message || e).slice(0, 200); log('error', { where, error: m }); say(where + ' failed: ' + m); };

  // Where the last track was, to tell "everything has played" from "stopped for another reason".
  let last = null;

  function report() {
    const it = mk.nowPlayingItem, a = it?.attributes || {};
    const full = (a.durationInMillis || 0) / 1000, dur = mk.currentPlaybackDuration || 0;
    const live = !!(a.isLive || it?.isLiveRadioStation);
    const s = { t: 'state', signedIn: !!mk.isAuthorized, previewOnly: !!mk.previewOnly, state: STATES[mk.playbackState] ?? String(mk.playbackState),
      source, title: a.name || it?.title || '', artist: a.artistName || '', album: a.albumName || '', isrc: a.isrc || '', ms: Math.round(a.durationInMillis || dur * 1000), index: Math.max(0, mk.nowPlayingItemIndex ?? 0), pos: Math.round(mk.currentPlaybackTime || 0),
      kind: !it ? 'none' : live ? 'live' : full && dur && dur + 5 < full ? 'preview' : 'full' };
    if (s.title && s.pos > 0) last = { onLast: s.index >= (mk.queue?.length || 1) - 1, left: dur - s.pos };
    s.finished = ['stopped', 'ended', 'completed'].includes(s.state) && !!last && last.onLast && last.left < 6;
    if (s.state === 'playing' && s.pos < 3) last = null;
    if (ui.now) {
      ui.auth.textContent = s.signedIn ? 'Sign out' : 'Sign in to Apple Music';
      ui.now.textContent = s.title ? s.title + (s.artist ? ' - ' + s.artist : '') : 'Nothing playing';
      ui.info.textContent = s.title ? `${s.state}, ${s.pos}s of ${Math.round(dur)}s` + (s.kind === 'preview' ? ' (preview only)' : '') : '';
    }
    send(s);
    return s;
  }

  function panel() {
    const el = (tag, css, text, onclick) => { const e = document.createElement(tag); e.style.cssText = css; if (text) e.textContent = text; if (onclick) e.onclick = onclick; return e; };
    const btn = 'padding:8px 14px;margin:0 6px 6px 0;border:0;border-radius:6px;background:#3a3a3e;color:#fff;font:13px Segoe UI;cursor:pointer';
    const line = 'margin:6px 0;font:13px Segoe UI;color:#bbb';
    const box = el('div', 'position:fixed;inset:0;z-index:99999;background:#1c1c1f;color:#fff;padding:16px;font:14px Segoe UI;overflow:auto');
    ui.auth = el('button', btn + ';background:#fa2d48', 'Sign in to Apple Music', async () => {
      try { if (mk.isAuthorized) await mk.unauthorize(); else await mk.authorize(); log('sign-in changed', { signedIn: !!mk.isAuthorized }); report(); loadPlaylists().catch(() => {}); } catch (e) { fail('sign-in', e); }
    });
    ui.link = el('input', 'width:100%;box-sizing:border-box;padding:9px;margin:8px 0;border:1px solid #444;border-radius:6px;background:#29292d;color:#fff;font:13px Segoe UI');
    ui.link.placeholder = 'Paste a music.apple.com link and press Enter';
    ui.link.onkeydown = e => { if (e.key === 'Enter') send({ t: 'link', link: ui.link.value }); };
    ui.now = el('div', 'margin:12px 0 4px;font:600 15px Segoe UI'); ui.info = el('div', line); ui.msg = el('div', line + ';color:#ffb340');
    box.append(ui.auth, ui.link, el('button', btn, 'Play / pause', () => cmd('toggle')), el('button', btn, 'Previous', () => cmd('previous')), el('button', btn, 'Next', () => cmd('next')), ui.now, ui.info, ui.msg);
    document.body.append(box);
  }

  window.__armin = { play, cmd };

  (async () => {
    for (let i = 0; i < 100 && !mk; i++) { try { mk = MusicKit.getInstance(); } catch {} if (!mk) await wait(250); }
    if (!mk) return trouble(await diagnose(), 'Apple player did not load', true);
    await wait(1000);
    for (const e of [...document.body.children]) if (!e.matches('audio,video,script') && !e.querySelector('audio,video')) e.remove();
    const missing = missingParts();
    if (missing.length) return trouble('changed', 'missing: ' + missing.join(', '), true);
    mk.bitrate = 256;
    mk.volume = CFG.test ? 0 : (CFG.volume ?? 100) / 100;
    mk.addEventListener('mediaPlaybackError', e => playFailed('playback', e));
    mk.addEventListener('playbackStateDidChange', () => report());
    panel();
    hasDrm = await drm();
    if (!hasDrm) say('DRM is not available, so only previews will play.');
    log('ready', { signedIn: !!mk.isAuthorized, drm: hasDrm, page: pageCountry });
    setReady();
    const moved = sessionStorage.arminWanted; delete sessionStorage.arminWanted;
    if (!wanted) { const first = moved ? JSON.parse(moved) : sessionStorage.arminStarted ? null : CFG.play; if (first) play(first); }
    sessionStorage.arminStarted = '1';
    const refresh = () => loadPlaylists().catch(e => log('playlists not loaded', { error: String(e?.message || e).slice(0, 120) }));
    refresh();
    setInterval(refresh, 30 * 60 * 1000);
    setInterval(() => {
      try { if (syncAccount() && waitingForSignIn) { waitingForSignIn = false; if (wanted) play(wanted); } watch(report()); } catch (e) { fail('state', e); }
    }, 2000);
  })().catch(async e => trouble(await diagnose(), e, true));
})();
