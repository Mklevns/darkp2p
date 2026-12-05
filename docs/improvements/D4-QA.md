# Phase D4 manual QA checklist (desktop app)

Run on each of:

| Platform | Session | Status |
|---|---|---|
| Windows 11 | — | not run |
| Windows 10 (22H2) | — | not run |
| Ubuntu 24.04 | GNOME, Wayland | not run |
| Fedora 41+ (KDE Plasma) or Kubuntu | X11 | not run |

These need real desktops, so none was run while building D4. Record each run in `PROGRESS.md` under Phase D4: the platform, the build (commit), the date, and every line that failed, with what happened.

**Setup:** a build of `darkp2p-app` and `darkp2p` (`cargo build --release -p app -p cli` in `desktop/`), side by side in one folder. The peer is a second machine with the page (https://darkp2p.com) or the CLI. On Linux, also test once with the keychain locked and once with no Secret Service (below).

## 1. Start, single instance and links

- [ ] 1.1 The app opens one window titled "darkp2p". A tray icon appears (Windows; GNOME needs the AppIndicator extension; KDE shows it).
- [ ] 1.2 Launch the app again: no second window; the first one comes to the front.
- [ ] 1.3 `darkp2p open <https link>` while the app runs: the running window shows "Join a darkp2p room on <server>?". Nothing joins until **Join** is clicked. **Not now** dismisses it.
- [ ] 1.4 Click a `darkp2p://darkp2p.com#<room>:<key>` link in a browser (make one from a share link by replacing `https://darkp2p.com/` with `darkp2p://darkp2p.com`). The browser asks to open darkp2p; the app asks before joining (1.3), whether or not it was already running.
- [ ] 1.5 Paste a share link into "Paste a darkp2p link" and click **Open**: the same question.
- [ ] 1.6 Paste text that is not a room link: "That is not a darkp2p room link." and no prompt.
- [ ] 1.7 Proxy or packet capture (e.g. mitmproxy, Wireshark on the signaling host): nothing after `#` in the link is ever sent to the server, in the HTTP request line, headers or WebSocket frames.

## 2. Room, link and safety number

- [ ] 2.1 **New room**: badges show TUNNEL: STANDBY and IP STATUS: WAITING FOR PEER; the share link is filled in.
- [ ] 2.2 **Copy** puts the link on the clipboard; **Clear clipboard** appears and empties it.
- [ ] 2.3 **QR** shows a code that a phone camera reads as the exact link; clicking again hides it.
- [ ] 2.4 Peer joins: the badges change as on the page, and the safety number appears. It matches the number the peer's page or CLI shows.
- [ ] 2.5 **Leave room** returns to the start screen; the peer sees the app leave.

## 3. Transfers

- [ ] 3.1 **Send files…** with three files: they go one after another; WAITING TO SEND lists the rest; each shows a progress bar, speed and time left.
- [ ] 3.2 **Send a folder…**: it arrives at the peer as one `<folder>.tar`.
- [ ] 3.3 Drop files and a folder on the window: they are queued as with the buttons.
- [ ] 3.4 **Cancel send** stops the current file; **Clear queue** empties the rest.
- [ ] 3.5 The peer sends a file: it is saved in the download folder (Settings), and FINISHED lists it with its SHA-256, which matches the sender's.
- [ ] 3.6 With "Unpack received folders" on, a received `.tar` becomes a folder and the archive is gone.
- [ ] 3.7 **Cancel receive** during an incoming file: the peer is told, and no part file is left.
- [ ] 3.8 A file larger than the free space minus 64 MiB is declined, and the peer sees "too large for the peer".
- [ ] 3.9 A received file named `CON.txt`, `..\x` or with right-to-left override characters is saved under a safe name inside the download folder.
- [ ] 3.10 **Open the download folder** opens it in the file manager.

## 4. Privacy switches

- [ ] 4.1 **Force WebSocket relay** on before the peer joins: TUNNEL shows the relay, and IP STATUS says the peer cannot see the address.
- [ ] 4.2 **Hide my IP** on during a direct transfer: the room rejoins under the relay (or TURN with Pro), and the file finishes there with the same hash.
- [ ] 4.3 **Connect through Tor** with Tor Browser (9150) or tor (9050) running: the room rejoins over Tor. A capture shows no UDP and no DNS lookups for the server from the app.
- [ ] 4.4 Tor on with no Tor proxy running: the log says so, and nothing goes out directly.
- [ ] 4.5 A custom Tor port in Settings is used.
- [ ] 4.6 The switches' wording is the page's.

## 5. Chat

- [ ] 5.1 With a peer that supports chat (page or CLI peer), the chat box appears; messages go both ways; the sender's line turns from dim to normal on delivery.
- [ ] 5.2 A message to a peer that left: marked "not delivered".

## 6. Tray, background, notifications and sleep

- [ ] 6.1 Close the window during a transfer (with a tray): the window hides, the transfer continues, and the tray tooltip says "darkp2p: transfer in progress" (never a file name). The tray's **Show darkp2p** brings it back; **Quit** ends the app and leaves the room.
- [ ] 6.2 Ubuntu GNOME Wayland without the AppIndicator extension: no tray; closing the window during a transfer minimizes it instead; closing when idle quits. Settings shows "no tray on this desktop".
- [ ] 6.3 With the window in the background, an incoming file and a chat message raise native notifications. They say "Your peer wants to send a file." and "Your peer sent a message.", with no file name.
- [ ] 6.4 Turn on "Show file names in notifications": the next notification names the file. Turn notifications off: none at all.
- [ ] 6.5 The window in front: no notifications.
- [ ] 6.6 During a long transfer, leave the computer idle past its sleep timeout: it does not sleep. After the transfer it sleeps normally. (Linux: `systemd-inhibit --list` shows darkp2p while sending. Windows: `powercfg /requests` shows it.)

## 7. "Send with darkp2p"

- [ ] 7.1 Settings, turn on **"Send with darkp2p" in the file manager's menu**.
- [ ] 7.2 Windows 11: right-click a file, **Show more options**, **Send with darkp2p**: the app opens (or comes forward) with the file queued. The same from **Send to → darkp2p**. Folders too.
- [ ] 7.3 Windows 10: the verb is in the main context menu.
- [ ] 7.4 Nautilus: right-click, **Scripts → Send with darkp2p** (several files selected).
- [ ] 7.5 Dolphin: right-click, **Send with darkp2p**.
- [ ] 7.6 Files queued while not in a room are sent as soon as a room is joined; the start screen says how many are waiting.
- [ ] 7.7 Turn the setting off: all the entries are gone (registry `HKCU\Software\Classes\*\shell\darkp2p.send`, SendTo shortcut, Nautilus script, Dolphin service menu).

## 8. Pro, keychain and the claim poller

- [ ] 8.1 Paste a valid Pro token and **Save**: "A Pro token is saved for <server>." It is in the system keychain (Windows Credential Manager, "darkp2p"; Seahorse or KWalletManager, service "darkp2p"), never in a file under the config folder.
- [ ] 8.2 Restart: the token is still there and the relay limit is the Pro one.
- [ ] 8.3 **Remove**: gone from the keychain.
- [ ] 8.4 Linux with no Secret Service (e.g. `env -u DBUS_SESSION_BUS_ADDRESS`, or a minimal WM session): the Pro panel says no keychain was found and that the token is kept in memory only. Saving still works for the session; after a restart it is gone; nothing in the config folder holds it.
- [ ] 8.5 **Pro, 1 day** (against a test server with NOWPayments sandbox): the invoice opens in the browser; the panel says it is waiting for the payment. Quit and restart the app during the wait: it still waits and polls (at most every 5 minutes).
- [ ] 8.6 Pay: within 5 minutes a notification says Pro is active and the token is saved.
- [ ] 8.7 Pay less than the amount (sandbox `partially_paid`): one notification and the panel say less than the invoice amount arrived; polling goes on.
- [ ] 8.8 A claim older than 48 hours (set the clock forward): it is dropped, with one notification.
- [ ] 8.9 Tor mode on: the invoice link is shown to copy into Tor Browser, not opened in the normal browser; claim requests go through Tor.

## 9. Settings and files

- [ ] 9.1 Change the download folder: the next file goes there; the choice survives a restart.
- [ ] 9.2 The settings file (`%APPDATA%\com.darkp2p.desktop\settings.json` or `~/.config/com.darkp2p.desktop/settings.json`) holds no token, room, link, IP address or file name.
- [ ] 9.3 A server that is not https (or an onion) is refused.
- [ ] 9.4 Windows 10 without WebView2: out of D4's scope (the D5 installer bootstraps it). Note what happens.
