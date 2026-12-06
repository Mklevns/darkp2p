// The window. It shows what the app sends it and calls the commands in
// command_names.rs; it holds no keys and builds no HTML from strings.
'use strict';

(() => {
  const { invoke } = window.__TAURI__.core;
  const { listen } = window.__TAURI__.event;
  const $ = (id) => document.getElementById(id);

  const MAX_LOG_LINES = 200;
  const MAX_CHAT_LINES = 200;
  const MAX_CHAT_INPUT = 16 * 1024;

  let room = null;
  let settings = null;
  let copied = false;
  /** Sent messages still waiting for delivery: local id → line. At most MAX_CHAT_LINES. */
  const sentChat = new Map();

  // ---- small helpers ----

  function el(tag, text, cls) {
    const e = document.createElement(tag);
    if (text !== undefined) e.textContent = text;
    if (cls) e.className = cls;
    return e;
  }

  function trim(list, max) {
    while (list.childElementCount > max) list.firstElementChild.remove();
  }

  function log(text, cls) {
    const line = el('div', text, cls || '');
    $('log').append(line);
    trim($('log'), MAX_LOG_LINES);
    line.scrollIntoView({ block: 'nearest' });
  }

  async function call(cmd, args) {
    try {
      return await invoke(cmd, args);
    } catch (e) {
      log(typeof e === 'string' ? e : 'Something went wrong.', 'err');
      throw e;
    }
  }

  function quiet(promise) {
    promise.catch(() => {});
  }

  function setBadge(node, badge) {
    if (!badge) {
      node.hidden = true;
      return;
    }
    node.hidden = false;
    node.textContent = badge.text;
    node.className = 'badge' + (badge.class ? ' ' + badge.class : '');
  }

  // As the page's formatBytes.
  function formatSize(n) {
    if (!Number.isFinite(n) || n < 0) return '?';
    if (n < 1024) return Math.round(n) + ' B';
    const units = ['KB', 'MB', 'GB', 'TB'];
    let v = n / 1024;
    let i = 0;
    while (v >= 1024 && i < units.length - 1) {
      v /= 1024;
      i += 1;
    }
    return v.toFixed(v >= 100 ? 0 : 1) + ' ' + units[i];
  }

  // ---- the room ----

  function showTransfer(t, box, label, bar, stats, verb) {
    box.hidden = !t;
    if (!t) return;
    label.textContent = verb + ': ' + t.name + ' (' + formatSize(t.size) + ')';
    bar.value = t.size > 0 ? Math.floor((t.done / t.size) * 100) : 0;
    stats.textContent = t.stats;
  }

  function renderRoom(view) {
    room = view;
    $('room').hidden = !view;
    $('lobby').hidden = !!view;
    if (!view) {
      $('qrBox').hidden = true;
      $('qrBtn').setAttribute('aria-expanded', 'false');
      $('chatLog').replaceChildren();
      sentChat.clear();
      return;
    }
    const s = view.status;
    setBadge($('modeBadge'), s.tunnel);
    setBadge($('ipBadge'), s.ip);
    setBadge($('sasBadge'), s.safety);
    $('sasNote').hidden = !s.safety;
    $('dropLabel').textContent = s.label;
    $('reconnectBtn').hidden = !s.canReconnect;
    $('resumeRelayBtn').hidden = !s.canResumeRelay;
    if ($('shareUrl').value !== view.link) {
      $('shareUrl').value = view.link;
      if (!$('qrBox').hidden) drawQr();
    }
    $('hideIpToggle').checked = view.hideIp;
    $('forceWsRelay').checked = view.forceRelay;
    $('torToggle').checked = view.tor;
    $('pickFilesBtn').disabled = false;
    $('pickFolderBtn').disabled = false;
    $('dropzone').classList.toggle('disabled', !view.canSend);

    showTransfer(view.outgoing, $('txBox'), $('txLabel'), $('progress'), $('txStats'), 'SENDING');
    showTransfer(view.incoming, $('rxPanel'), $('rxLabel'), $('rxProgress'), $('rxStats'), 'RECEIVING');

    $('queueBox').hidden = view.queue.length === 0;
    $('queueLabel').textContent = 'WAITING TO SEND (' + view.queue.length + '):';
    $('queueList').replaceChildren(...view.queue.slice(0, 50).map((n) => el('li', n)));

    $('historyBox').hidden = view.history.length === 0;
    $('historyList').replaceChildren(
      ...view.history.map((h) => {
        const li = el('li', (h.direction === 'sent' ? '↑ ' : '↓ ') + h.name + ' (' + formatSize(h.size) + ')');
        if (h.sha256) li.append(el('div', 'SHA-256 ' + h.sha256, 'hash'));
        return li;
      }),
    );
    $('chatBox').hidden = !view.chat;
  }

  // ---- share link, clipboard, QR ----

  $('copyBtn').addEventListener('click', async () => {
    if (!room) return;
    try {
      await navigator.clipboard.writeText(room.link);
      copied = true;
      $('clearClipBtn').hidden = false;
      log('Link copied. It holds the room key: paste it only to the person you are sending to.', 'ok');
    } catch {
      log('The clipboard is not available: select the link and copy it.', 'err');
    }
  });

  $('clearClipBtn').addEventListener('click', async () => {
    try {
      await navigator.clipboard.writeText('');
      copied = false;
      $('clearClipBtn').hidden = true;
      log('Clipboard cleared.', 'ok');
    } catch {
      log('The clipboard could not be cleared.', 'err');
    }
  });

  async function drawQr() {
    let rows;
    try {
      rows = await call('qr_code');
    } catch {
      return;
    }
    const canvas = $('qrCanvas');
    const margin = 4;
    const n = rows.length + margin * 2;
    const scale = Math.max(2, Math.floor(240 / n));
    canvas.width = n * scale;
    canvas.height = n * scale;
    const ctx = canvas.getContext('2d');
    ctx.fillStyle = '#fff';
    ctx.fillRect(0, 0, canvas.width, canvas.height);
    ctx.fillStyle = '#000';
    rows.forEach((row, y) => {
      for (let x = 0; x < row.length; x++) {
        if (row[x] === '1') ctx.fillRect((x + margin) * scale, (y + margin) * scale, scale, scale);
      }
    });
  }

  $('qrBtn').addEventListener('click', () => {
    const open = $('qrBox').hidden;
    $('qrBox').hidden = !open;
    $('qrBtn').setAttribute('aria-expanded', String(open));
    if (open) drawQr();
  });

  // ---- privacy switches ----

  function privacyChanged() {
    quiet(
      call('set_privacy', {
        privacy: {
          hideIp: $('hideIpToggle').checked,
          forceRelay: $('forceWsRelay').checked,
          tor: $('torToggle').checked,
        },
      }),
    );
  }
  ['hideIpToggle', 'forceWsRelay', 'torToggle'].forEach((id) => $(id).addEventListener('change', privacyChanged));

  // ---- joining ----

  // The join being asked about: the answer names it, so a link that
  // arrives meanwhile cannot be joined by a click meant for this one.
  let joinId = null;

  function askJoin(join) {
    joinId = join.id;
    $('joinText').textContent = 'Join a darkp2p room on ' + join.server + '?';
    $('joinBox').hidden = false;
    $('joinYes').focus();
  }

  $('joinYes').addEventListener('click', () => {
    $('joinBox').hidden = true;
    quiet(call('answer_join', { accept: true, id: joinId }));
  });
  $('joinNo').addEventListener('click', () => {
    $('joinBox').hidden = true;
    quiet(call('answer_join', { accept: false, id: joinId }));
  });

  $('newRoomBtn').addEventListener('click', () => quiet(call('new_room')));

  async function openPasted() {
    const text = $('pasteLink').value.trim();
    if (!text) return;
    try {
      const join = await call('open_link', { text });
      $('pasteLink').value = '';
      askJoin(join);
    } catch {
      /* told in the log */
    }
  }
  $('openLinkBtn').addEventListener('click', openPasted);
  $('pasteLink').addEventListener('keydown', (e) => {
    if (e.key === 'Enter') openPasted();
  });

  $('leaveBtn').addEventListener('click', () => quiet(call('leave_room')));
  $('reconnectBtn').addEventListener('click', () => quiet(call('reconnect')));
  $('resumeRelayBtn').addEventListener('click', () => quiet(call('resume_relay')));

  // ---- sending and receiving ----

  $('pickFilesBtn').addEventListener('click', () => quiet(call('pick_files')));
  $('pickFolderBtn').addEventListener('click', () => quiet(call('pick_folder')));
  $('cancelBtn').addEventListener('click', () => quiet(call('cancel_send')));
  $('clearQueueBtn').addEventListener('click', () => quiet(call('clear_queue')));
  $('cancelRxBtn').addEventListener('click', () => quiet(call('cancel_receive')));
  $('openDirBtn').addEventListener('click', () => quiet(call('open_download_dir')));

  function showPendingSend(n) {
    $('pendingSend').hidden = n === 0;
    $('pendingSend').textContent =
      n === 1 ? '1 item will be sent once you are in a room.' : n + ' items will be sent once you are in a room.';
  }

  // ---- chat ----

  function chatLine(text, cls) {
    const line = el('div', text, 'chat-line ' + cls);
    $('chatLog').append(line);
    trim($('chatLog'), MAX_CHAT_LINES);
    line.scrollIntoView({ block: 'nearest' });
    return line;
  }

  async function sendChat() {
    const text = $('chatInput').value;
    if (!text.trim()) return;
    if (new TextEncoder().encode(text).length > MAX_CHAT_INPUT) {
      log('The message is too long.', 'err');
      return;
    }
    let id;
    try {
      id = await call('send_chat', { text });
    } catch {
      return;
    }
    $('chatInput').value = '';
    const line = chatLine('you: ' + text, 'mine pending');
    sentChat.set(id, line);
    while (sentChat.size > MAX_CHAT_LINES) sentChat.delete(sentChat.keys().next().value);
  }
  $('chatSendBtn').addEventListener('click', sendChat);
  $('chatInput').addEventListener('keydown', (e) => {
    if (e.key === 'Enter') sendChat();
  });

  // ---- Pro ----

  function renderToken(state) {
    $('tokenState').textContent = state.hasToken
      ? 'A Pro token is saved for ' + state.settings.server + '.'
      : 'No Pro token for ' + state.settings.server + '.';
    $('clearTokenBtn').hidden = !state.hasToken;
    $('keychainNote').hidden = state.keychain !== 'unavailable';
    const c = state.claim;
    $('claimState').hidden = !c;
    // One checkout at a time: the app refuses another while one waits.
    document.querySelectorAll('.tier').forEach((b) => {
      b.disabled = !!c;
    });
    if (c) {
      const tier = c.tier === 'pro-1d' ? 'Pro, 1 day' : 'Pro, 30 days';
      $('claimState').textContent =
        'Waiting for the payment of ' + tier + ' (started ' + new Date(c.startedAt).toLocaleString() + ').' +
        (c.note ? ' ' + c.note : '');
    }
  }

  $('saveTokenBtn').addEventListener('click', async () => {
    const token = $('proToken').value.trim();
    if (!token) return;
    try {
      await invoke('save_token', { token });
      log('Token saved in the system keychain.', 'ok');
    } catch (e) {
      log(typeof e === 'string' ? e : 'The token could not be saved.', 'err');
    }
    $('proToken').value = '';
    refresh();
  });

  $('clearTokenBtn').addEventListener('click', async () => {
    quiet(call('clear_token'));
    refresh();
  });

  document.querySelectorAll('.tier').forEach((b) =>
    b.addEventListener('click', async () => {
      let r;
      try {
        r = await call('pro_checkout', { tier: b.dataset.tier });
      } catch {
        return;
      }
      $('invoiceRow').hidden = r.opened;
      if (r.opened) {
        log('The invoice opened in your browser. The token is saved here once the payment arrives.', 'ok');
      } else {
        $('invoiceUrl').value = r.url || '';
        log('Open the invoice in Tor Browser (copy the link). The token is saved here once the payment arrives.', 'ok');
      }
      if (r.claimNotSaved) {
        log('No system keychain: if the app closes before the payment arrives, the token is lost.', 'err');
      }
      refresh();
    }),
  );

  $('copyInvoiceBtn').addEventListener('click', () => {
    quiet(navigator.clipboard.writeText($('invoiceUrl').value));
  });

  // ---- settings ----

  function renderSettings(state) {
    settings = state.settings;
    $('downloadDir').value = state.downloadDir;
    $('extractToggle').checked = settings.extract;
    $('notifyToggle').checked = settings.notify;
    $('notifyNamesToggle').checked = settings.notifyNames;
    $('notifyNamesToggle').disabled = !settings.notify;
    $('fileManagerToggle').checked = state.fileManager;
    $('serverInput').value = settings.server;
    $('socksPort').value = settings.socksPort ? String(settings.socksPort) : '';
    $('updateBox').hidden = !state.updates;
    $('updateCheckToggle').checked = settings.updateCheck;
    $('updateAsk').hidden = !state.updates || settings.updateAsked;
    // A version the startup check found before this window was listening.
    if (state.availableUpdate && $('installUpdateBtn').hidden) showUpdate(state.availableUpdate);
    $('versionNote').textContent = 'darkp2p ' + state.version + (state.updates ? '' : ' • this build does not update itself') + (state.tray ? '' : ' • no tray on this desktop: keep the window open during transfers');
    if (!room) {
      $('hideIpToggle').checked = settings.hideIp;
      $('forceWsRelay').checked = settings.forceRelay;
      $('torToggle').checked = settings.tor;
    }
  }

  async function patch(p) {
    try {
      renderSettings({ ...(await refreshState()), settings: await call('update_settings', { patch: p }) });
    } catch {
      refresh();
    }
  }

  $('extractToggle').addEventListener('change', (e) => patch({ extract: e.target.checked }));
  $('notifyToggle').addEventListener('change', (e) => patch({ notify: e.target.checked }));
  $('notifyNamesToggle').addEventListener('change', (e) => patch({ notifyNames: e.target.checked }));
  $('saveServerBtn').addEventListener('click', () => {
    const port = $('socksPort').value.trim();
    const n = port === '' ? 0 : Number(port);
    if (!Number.isInteger(n) || n < 0 || n > 65535) {
      log('The Tor port is a number from 1 to 65535.', 'err');
      return;
    }
    patch({ server: $('serverInput').value, socksPort: n });
  });
  // ---- updates ----

  function showUpdate(version) {
    $('installUpdateBtn').hidden = !version;
    $('installUpdateBtn').textContent = version ? 'Install ' + version : 'Install';
    $('updateNote').textContent = version
      ? 'darkp2p ' + version + ' is available. Its signature is checked before it is installed.'
      : 'This is the newest version.';
  }

  $('updateCheckToggle').addEventListener('change', (e) => patch({ updateCheck: e.target.checked, updateAsked: true }));
  $('updateAskYes').addEventListener('click', () => patch({ updateCheck: true, updateAsked: true }));
  $('updateAskNo').addEventListener('click', () => patch({ updateCheck: false, updateAsked: true }));
  $('checkUpdateBtn').addEventListener('click', async () => {
    $('checkUpdateBtn').disabled = true;
    $('updateNote').textContent = 'Checking…';
    try {
      showUpdate((await call('check_update')).version);
    } catch (e) {
      $('installUpdateBtn').hidden = true;
      $('updateNote').textContent = String(e);
    }
    $('checkUpdateBtn').disabled = false;
  });
  $('installUpdateBtn').addEventListener('click', async () => {
    $('installUpdateBtn').disabled = true;
    $('checkUpdateBtn').disabled = true;
    $('updateNote').textContent = 'Downloading and checking the update…';
    try {
      await call('install_update');
      $('installUpdateBtn').hidden = true;
      $('updateNote').textContent = 'The update is installed. Close darkp2p and start it again to use it.';
    } catch (e) {
      // The site may offer another version now; the app keeps that one.
      const next = (await refreshState().catch(() => ({}))).availableUpdate;
      showUpdate(next);
      $('installUpdateBtn').hidden = !next;
      $('updateNote').textContent = String(e);
    }
    $('installUpdateBtn').disabled = false;
    $('checkUpdateBtn').disabled = false;
  });

  $('chooseDirBtn').addEventListener('click', async () => {
    quiet(call('choose_download_dir').then(refresh));
  });
  $('fileManagerToggle').addEventListener('change', async (e) => {
    try {
      e.target.checked = await call('set_file_manager', { enabled: e.target.checked });
    } catch {
      e.target.checked = !e.target.checked;
    }
  });

  // ---- events from the app ----

  async function refreshState() {
    return call('get_state');
  }

  async function refresh() {
    let state;
    try {
      state = await refreshState();
    } catch {
      return;
    }
    renderSettings(state);
    renderToken(state);
    renderRoom(state.room);
    showPendingSend(state.pendingSend);
    if (state.pendingJoin) askJoin(state.pendingJoin);
  }

  listen('room', (e) => renderRoom(e.payload));
  listen('log', (e) => log(e.payload.text, e.payload.class));
  listen('update', (e) => showUpdate(String(e.payload)));
  listen('chat', (e) => {
    const c = e.payload;
    if (c.kind === 'received') {
      chatLine('peer: ' + c.text, 'theirs');
    } else if (c.kind === 'delivered') {
      const line = sentChat.get(c.id);
      if (line) line.classList.remove('pending');
      sentChat.delete(c.id);
    } else if (c.kind === 'failed') {
      const line = sentChat.get(c.id);
      if (line) {
        line.classList.remove('pending');
        line.classList.add('failed');
        line.append(el('span', ' (not delivered: ' + c.reason + ')'));
      }
      sentChat.delete(c.id);
    }
  });
  listen('join-request', (e) => askJoin(e.payload));
  listen('pending-send', (e) => showPendingSend(e.payload));
  listen('claim', () => refresh());

  // The window going away is a good time to drop a copied link.
  window.addEventListener('beforeunload', () => {
    if (copied) quiet(navigator.clipboard.writeText(''));
  });

  refresh();
})();
