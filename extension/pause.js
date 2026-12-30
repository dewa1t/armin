// Runs in the page itself so it can reach Apple's player.
addEventListener('armin-pause', () => { try { MusicKit.getInstance().pause(); } catch {} });
