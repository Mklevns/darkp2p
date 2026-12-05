//! `darkp2p`: the command-line client.
//!
//! `darkp2p link` prints a new room link; `darkp2p send` sends files and
//! folders to the peer in a room and `darkp2p receive` saves what the peer
//! sends. Both run headless: status goes to standard error, and a few stable
//! lines to standard output (`safety-number`, `transport`, `sha256`, `sent`,
//! `saved`, `extracted`). `darkp2p open` hands a link or files to the desktop
//! app instead (started, or the one already running).

mod files;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use protocol::link::RoomLink;
use protocol::room::{Hidden, LocalPolicy, Notice, RoomInput, RoomState, Transport};
use protocol::sas::SafetyNumber;
use transport::{NetworkProfile, Offered, Room, RoomOptions, RoomUpdate, RtcSupport};

use files::CliIo;
use storage::source::Source;

const USAGE: &str = "\
usage: darkp2p link [--origin <url>]
       darkp2p send <link> <path>... [options]
       darkp2p receive <link> [--dir <directory>] [--count <n>] [--extract] [options]
       darkp2p open <link> | <path>...
       darkp2p --version

Each path is a file or a folder; a folder goes as one <folder>.tar, which
'receive --extract' unpacks (files and folders only, never over anything).
A file the destination cannot hold is declined. The SHA-256 of each file
sent or saved is printed for comparing with the peer's.

options:
  --relay             always use the server's WebSocket relay
  --hide-ip           never let the peer see this device's address (TURN or relay)
  --no-webrtc         do not use WebRTC at all (the relay carries everything)
  --tor               connect only through Tor (SOCKS5h on 127.0.0.1:9050 or 9150)
  --socks <addr:port> the Tor SOCKS proxy to use (implies --tor)
  --token-file <path> a Pro token, read from this file (or DARKP2P_TOKEN)
  --timeout <seconds> give up after this long (default: never)
  --control           read 'hide-ip on|off' and 'tor on|off' lines on standard
                      input; the room is rejoined under the new setting

'open' gives the link (the app asks before joining) or the files to the
desktop app, darkp2p-app, installed next to this program.

The link is the whole URL with its #fragment: it holds the room key.";

const DEFAULT_ORIGIN: &str = "https://darkp2p.com";

/// No `Debug`: the link holds the room key.
#[derive(Default)]
struct Options {
    link: Option<String>,
    paths: Vec<PathBuf>,
    dir: Option<PathBuf>,
    count: Option<u32>,
    extract: bool,
    origin: Option<String>,
    relay: bool,
    hide_ip: bool,
    no_webrtc: bool,
    tor: bool,
    socks: Option<SocketAddr>,
    token_file: Option<PathBuf>,
    timeout: Option<u64>,
    control: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    Link,
    Send,
    Receive,
}

fn parse(args: &[String]) -> Result<(Command, Options), String> {
    let (command, rest) = match args.split_first() {
        Some((c, rest)) => (
            match c.as_str() {
                "link" => Command::Link,
                "send" => Command::Send,
                "receive" => Command::Receive,
                other => return Err(format!("unknown command {other:?}")),
            },
            rest,
        ),
        None => return Err("no command".into()),
    };
    let mut o = Options::default();
    let mut it = rest.iter();
    while let Some(arg) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match arg.as_str() {
            "--relay" => o.relay = true,
            "--hide-ip" => o.hide_ip = true,
            "--no-webrtc" => o.no_webrtc = true,
            "--tor" => o.tor = true,
            "--control" => o.control = true,
            "--socks" => {
                let v = value("--socks")?;
                o.socks = Some(
                    v.parse()
                        .map_err(|_| format!("--socks: {v:?} is not an address and port"))?,
                );
                o.tor = true;
            }
            "--token-file" => o.token_file = Some(value("--token-file")?.into()),
            "--timeout" => {
                o.timeout = Some(
                    value("--timeout")?
                        .parse()
                        .map_err(|_| "--timeout: seconds")?,
                )
            }
            "--extract" if command == Command::Receive => o.extract = true,
            "--dir" if command == Command::Receive => o.dir = Some(value("--dir")?.into()),
            "--count" if command == Command::Receive => {
                let n: u32 = value("--count")?.parse().map_err(|_| "--count: a number")?;
                if n == 0 {
                    return Err("--count: at least 1".into());
                }
                o.count = Some(n);
            }
            "--origin" if command == Command::Link => o.origin = Some(value("--origin")?),
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            s if command != Command::Link && o.link.is_none() => o.link = Some(s.to_owned()),
            s if command == Command::Send => o.paths.push(s.into()),
            s => return Err(format!("unexpected argument {s:?}")),
        }
    }
    match command {
        Command::Link => {}
        Command::Send if o.link.is_none() || o.paths.is_empty() => {
            return Err("send needs a link and at least one file or folder".into());
        }
        Command::Receive if o.link.is_none() => return Err("receive needs a link".into()),
        _ => {}
    }
    Ok((command, o))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["--version" | "-V"] => {
            println!("darkp2p {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        ["--help" | "-h"] => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        ["open", rest @ ..] => return open(rest),
        _ => {}
    }
    let (command, options) = match parse(&args) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("darkp2p: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    if command == Command::Link {
        return link(options.origin.as_deref().unwrap_or(DEFAULT_ORIGIN));
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("darkp2p: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(command, options)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("darkp2p: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The arguments for the desktop app: a room link as is, or `--send` and
/// the paths made absolute (the running app has its own working directory).
fn open_args(rest: &[&str]) -> Result<Vec<String>, String> {
    match rest {
        [] => Err("open needs a link or at least one file or folder".into()),
        [link] if link.starts_with("darkp2p://") || RoomLink::parse(link).is_some() => {
            Ok(vec![(*link).to_owned()])
        }
        paths => {
            let mut args = vec!["--send".to_owned()];
            for p in paths {
                if p.starts_with("--") {
                    return Err(format!("unknown option {p}"));
                }
                let abs = std::path::absolute(p).map_err(|e| format!("{p}: {e}"))?;
                if !abs.exists() {
                    return Err(format!("{p}: no such file or folder"));
                }
                args.push(abs.to_string_lossy().into_owned());
            }
            Ok(args)
        }
    }
}

fn open(rest: &[&str]) -> ExitCode {
    let args = match open_args(rest) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("darkp2p: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let app = std::env::current_exe()
        .ok()
        .and_then(|exe| {
            Some(
                exe.parent()?
                    .join(format!("darkp2p-app{}", std::env::consts::EXE_SUFFIX)),
            )
        })
        .filter(|p| p.is_file());
    let Some(app) = app else {
        eprintln!("darkp2p: the desktop app (darkp2p-app) is not installed next to this program");
        return ExitCode::FAILURE;
    };
    // A second app hands its arguments to the running one and exits.
    match std::process::Command::new(app).args(args).spawn() {
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("darkp2p: the desktop app did not start: {e}");
            ExitCode::FAILURE
        }
    }
}

fn link(origin: &str) -> ExitCode {
    let mut id = [0u8; 16];
    let mut key = [0u8; 32];
    if getrandom::fill(&mut id)
        .and(getrandom::fill(&mut key))
        .is_err()
    {
        eprintln!("darkp2p: the OS random generator failed");
        return ExitCode::FAILURE;
    }
    match RoomLink::generate(origin, id, key) {
        Some(link) => {
            println!("{}", link.share_url());
            ExitCode::SUCCESS
        }
        None => {
            eprintln!(
                "darkp2p: {origin:?} is not an https origin (http only for localhost and .onion)"
            );
            ExitCode::from(2)
        }
    }
}

fn read_token(options: &Options) -> Result<String, String> {
    let raw = match &options.token_file {
        Some(path) => std::fs::read_to_string(path).map_err(|e| format!("--token-file: {e}"))?,
        None => std::env::var("DARKP2P_TOKEN").unwrap_or_default(),
    };
    Ok(raw.trim().to_owned())
}

async fn profile(options: &Options, tor: bool) -> Result<NetworkProfile, String> {
    if !tor {
        return Ok(NetworkProfile::Clearnet);
    }
    let socks = match options.socks {
        Some(addr) => addr,
        None => transport::socks::detect_tor()
            .await
            .ok_or("no Tor SOCKS proxy on 127.0.0.1:9050 or 9150 (start Tor, or give --socks)")?,
    };
    // A fresh value per room: Tor keeps this room's streams on their own circuit.
    let mut r = [0u8; 16];
    getrandom::fill(&mut r).map_err(|e| e.to_string())?;
    Ok(NetworkProfile::Tor {
        socks,
        isolation: Some(protocol::bytes::to_hex(&r)),
    })
}

/// A line on standard input with `--control`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Control {
    HideIp(bool),
    Tor(bool),
}

fn parse_control(line: &str) -> Option<Control> {
    let mut words = line.split_whitespace();
    let (what, value, rest) = (words.next()?, words.next()?, words.next());
    let on = match value {
        "on" => true,
        "off" => false,
        _ => return None,
    };
    match (what, rest) {
        ("hide-ip", None) => Some(Control::HideIp(on)),
        ("tor", None) => Some(Control::Tor(on)),
        _ => None,
    }
}

/// Reads control lines from standard input; at most a few wait unread.
fn spawn_control() -> tokio::sync::mpsc::Receiver<Control> {
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    tokio::spawn(async move {
        use tokio::io::AsyncBufReadExt;
        let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            match parse_control(&line) {
                Some(c) => {
                    if tx.send(c).await.is_err() {
                        return;
                    }
                }
                None => {
                    eprintln!("darkp2p: control: expected \"hide-ip on|off\" or \"tor on|off\"")
                }
            }
        }
    });
    rx
}

/// What `send` still has to do.
#[derive(Debug)]
struct Outbox {
    files: Vec<PathBuf>,
    next: usize,
    in_flight: bool,
    /// The I/O state holds item `next`, opened, for an offer the room has not
    /// taken yet (it stopped being ready while the item was listed).
    prepared: bool,
    /// Item `next` was offered and the room's answer has not come yet.
    offering: bool,
}

impl Outbox {
    /// The file on its way did not arrive: it goes again next, opened afresh.
    fn requeue(&mut self) {
        if self.in_flight {
            self.in_flight = false;
            self.next -= 1;
        }
        self.prepared = false;
        self.offering = false;
    }
}

/// What survives a rejoin.
#[derive(Debug)]
struct Progress {
    outbox: Outbox,
    saved: u32,
    wanted: u32,
    /// Unpack each received `.tar`.
    extract: bool,
}

/// How one room ended.
enum End {
    Done(Result<(), String>),
    /// Tor was turned on or off: join again on the other profile.
    Rejoin,
}

async fn run(command: Command, options: Options) -> Result<(), String> {
    let link_text = options.link.as_deref().unwrap_or_default();
    let link =
        RoomLink::parse(link_text).ok_or("not a room link (the whole URL with its #fragment)")?;
    let dir = options.dir.clone().unwrap_or_else(|| PathBuf::from("."));
    let dir = storage::names::destination(&dir)
        .map_err(|e| format!("{} is not a usable directory: {e}", dir.display()))?;
    for path in &options.paths {
        if !path.is_file() && !path.is_dir() {
            return Err(format!("{} is not a file or folder", path.display()));
        }
    }
    let token = read_token(&options)?;
    let io = Arc::new(Mutex::new(CliIo::new(dir.clone())));
    let mut control = options.control.then(spawn_control);
    let mut progress = Progress {
        outbox: Outbox {
            files: options.paths.clone(),
            next: 0,
            in_flight: false,
            prepared: false,
            offering: false,
        },
        saved: 0,
        wanted: options.count.unwrap_or(1),
        extract: options.extract,
    };
    let mut tor = options.tor;
    let mut hide_ip = options.hide_ip;
    let deadline = async {
        match options.timeout {
            Some(s) => tokio::time::sleep(Duration::from_secs(s)).await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(deadline);
    loop {
        let profile = profile(&options, tor).await?;
        let webrtc = (!options.no_webrtc && !profile.is_tor()).then(RtcSupport::default);
        let policy = LocalPolicy {
            force_ws_relay: options.relay,
            hide_ip,
            web_rtc_available: webrtc.is_some(),
            ..LocalPolicy::default()
        };
        let (room, updates) = Room::start(
            link.clone(),
            RoomOptions {
                profile,
                policy,
                token: token.clone(),
                webrtc,
            },
            io.clone(),
        )
        .map_err(|e| e.to_string())?;
        let end = drive(
            command,
            &room,
            updates,
            &io,
            &dir,
            &mut progress,
            &mut control,
            &mut deadline,
            (&mut tor, &mut hide_ip, policy),
        )
        .await;
        room.close().await;
        match end {
            End::Done(result) => return result,
            End::Rejoin => {
                // A file that was on its way is offered again on the new connection.
                progress.outbox.requeue();
                eprintln!(
                    "darkp2p: rejoining {}",
                    if tor { "through Tor" } else { "without Tor" }
                );
            }
        }
    }
}

/// Runs one room until it ends or must be joined again.
#[allow(clippy::too_many_arguments)]
async fn drive(
    command: Command,
    room: &Room,
    mut updates: tokio::sync::mpsc::Receiver<RoomUpdate>,
    io: &Arc<Mutex<CliIo>>,
    dest: &std::path::Path,
    progress: &mut Progress,
    control: &mut Option<tokio::sync::mpsc::Receiver<Control>>,
    deadline: &mut std::pin::Pin<&mut impl std::future::Future<Output = ()>>,
    (tor, hide_ip, mut policy): (&mut bool, &mut bool, LocalPolicy),
) -> End {
    let mut accepting = false;
    let mut shown_sas: Option<String> = None;
    let mut shown_transport: Option<Transport> = None;
    let done = |r: Result<(), String>| End::Done(r);
    loop {
        let update = tokio::select! {
            u = updates.recv() => match u {
                Some(u) => u,
                None => return done(Err("the room stopped".to_owned())),
            },
            Some(c) = async {
                match control.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                match c {
                    Control::Tor(on) if on != *tor => {
                        *tor = on;
                        return End::Rejoin;
                    }
                    Control::HideIp(on) if on != *hide_ip => {
                        *hide_ip = on;
                        policy.hide_ip = on;
                        room.post(RoomInput::SetPolicy(policy)).await;
                    }
                    _ => {}
                }
                continue;
            }
            _ = deadline.as_mut() => return done(Err("timed out".to_owned())),
            _ = tokio::signal::ctrl_c() => return done(Err("interrupted".to_owned())),
        };
        let outbox = &mut progress.outbox;
        match update {
            RoomUpdate::Notice(event) => {
                eprintln!("darkp2p: {:?}", event.notice);
                match event.notice {
                    Notice::Delivered => {
                        outbox.in_flight = false;
                        if let Some(hash) = io.lock().ok().and_then(|io| io.outgoing_sha256()) {
                            println!("sha256 {hash}");
                        }
                        println!("sent {}/{}", outbox.next, outbox.files.len());
                        if outbox.next == outbox.files.len() {
                            return done(Ok(()));
                        }
                    }
                    Notice::Saved => {
                        progress.saved += 1;
                        let saved = io.lock().ok().and_then(|io| {
                            io.saved.last().map(|s| (s.path.clone(), s.sha256.clone()))
                        });
                        if let Some((_, hash)) = &saved {
                            println!("sha256 {hash}");
                        }
                        println!("saved {}/{}", progress.saved, progress.wanted);
                        if progress.extract
                            && let Some((path, _)) = saved
                            && path
                                .extension()
                                .is_some_and(|e| e.eq_ignore_ascii_case("tar"))
                        {
                            unpack(path).await;
                        }
                        if command == Command::Receive && progress.saved >= progress.wanted {
                            return done(Ok(()));
                        }
                    }
                    // The connection under the transfer was replaced (Hide my IP
                    // changed, the peer reconnected): offer the file again.
                    Notice::SendInterrupted => outbox.requeue(),
                    n @ (Notice::NotSentDeclined
                    | Notice::NotSentPeerBusy
                    | Notice::NotSentTooLargeForPeer
                    | Notice::SendAborted
                    | Notice::SendCancelled
                    | Notice::ReceiverAborted
                    | Notice::SentUnconfirmed
                    | Notice::DoesNotFitRelay
                    | Notice::FileTooLarge) => return done(Err(format!("not sent: {n:?}"))),
                    // Likewise: the sender may offer it again, so keep waiting.
                    Notice::ReceiveInterrupted => {}
                    n @ (Notice::ReceiveAborted | Notice::SenderAborted)
                        if command == Command::Receive =>
                    {
                        return done(Err(format!("not received: {n:?}")));
                    }
                    _ => {}
                }
            }
            RoomUpdate::Chat(_) => {}
            RoomUpdate::Offered(offered) => {
                outbox.offering = false;
                // Not ready: it stays prepared and is offered at the next
                // ready snapshot. Refused: a notice ends the run.
                if offered == Offered::Taken {
                    outbox.prepared = false;
                    outbox.next += 1;
                    outbox.in_flight = true;
                }
            }
            RoomUpdate::Snapshot(snap) => {
                match &snap.state {
                    RoomState::Ready(ready) => {
                        if shown_transport != Some(ready.transport) {
                            shown_transport = Some(ready.transport);
                            println!(
                                "transport {}",
                                match ready.transport {
                                    Transport::Direct => "direct",
                                    Transport::Turn => "turn",
                                    Transport::WsRelay => "relay",
                                }
                            );
                        }
                        if let Some(SafetyNumber::Shown(n)) = &ready.safety_number
                            && shown_sas.as_ref() != Some(n)
                        {
                            shown_sas = Some(n.clone());
                            println!("safety-number {n}");
                        }
                    }
                    RoomState::RelayIdle => room.post(RoomInput::ResumeRelay).await,
                    s @ (RoomState::KeyMismatch
                    | RoomState::PeerOutdated
                    | RoomState::SafetyCheckFailed
                    | RoomState::RelayExhausted { .. }
                    | RoomState::Fatal(_)) => {
                        return done(Err(format!("the room ended: {s:?}")));
                    }
                    _ => {}
                }
                // Receive: accept each offer into a fresh part file.
                match &snap.incoming {
                    Some(inc) if inc.phase == "offered" && command == Command::Receive => {
                        if !accepting {
                            accepting = true;
                            // The name it will be saved under decides whether it is unpacked.
                            let tar = storage::names::safe_file_name(&inc.name)
                                .to_ascii_lowercase()
                                .ends_with(".tar");
                            let copies = if progress.extract && tar { 2 } else { 1 };
                            match storage::space::fits(dest, inc.size, copies) {
                                Ok(true) => {}
                                Ok(false) => {
                                    eprintln!("darkp2p: declined a file: not enough free space");
                                    room.post(RoomInput::DeclineIncoming(
                                        protocol::ctrl::DeclineReason::Size,
                                    ))
                                    .await;
                                    continue;
                                }
                                Err(e) => eprintln!("darkp2p: free space unknown: {e}"),
                            }
                            let prepared = io
                                .lock()
                                .map_err(|_| "I/O state lost".to_owned())
                                .and_then(|mut io| {
                                    io.prepare_incoming(inc.transfer, &inc.name)
                                        .map_err(|e| e.to_string())
                                });
                            match prepared {
                                Ok(()) => room.post(RoomInput::AcceptIncoming).await,
                                Err(e) => {
                                    eprintln!("darkp2p: cannot save: {e}");
                                    room.post(RoomInput::DeclineIncoming(
                                        protocol::ctrl::DeclineReason::User,
                                    ))
                                    .await;
                                }
                            }
                        }
                    }
                    _ => accepting = false,
                }
                // Send: offer the next file whenever the room can take one.
                if command == Command::Send
                    && snap.can_send
                    && !outbox.in_flight
                    && !outbox.offering
                    && outbox.next < outbox.files.len()
                {
                    if !outbox.prepared {
                        let path = outbox.files[outbox.next].clone();
                        // Listing a large folder takes a while: off the async threads.
                        let opened = tokio::task::spawn_blocking(move || Source::open(&path))
                            .await
                            .map_err(|e| e.to_string())
                            .and_then(|r| r.map_err(|e| e.to_string()));
                        let source = match opened {
                            Ok(s) => s,
                            Err(e) => {
                                return done(Err(format!(
                                    "item {} cannot be sent: {e}",
                                    outbox.next + 1
                                )));
                            }
                        };
                        if source.skipped() > 0 {
                            eprintln!(
                                "darkp2p: {} links or special files left out of a folder",
                                source.skipped()
                            );
                        }
                        match io.lock() {
                            Ok(mut io) => io.set_outgoing(source),
                            Err(_) => return done(Err("I/O state lost".to_owned())),
                        }
                        outbox.prepared = true;
                    }
                    let offer = io.lock().ok().and_then(|io| io.outgoing_offer());
                    let Some((name, size, mime)) = offer else {
                        return done(Err("I/O state lost".to_owned()));
                    };
                    // The answer comes as an update (`Offered`).
                    room.offer(Hidden(name), size, mime).await;
                    outbox.offering = true;
                }
            }
        }
    }
}

/// Unpacks a received folder beside its archive, then deletes the archive.
/// A refused or failed unpack keeps the archive.
async fn unpack(archive: PathBuf) {
    let result = tokio::task::spawn_blocking(move || {
        let dir = archive.parent().map(PathBuf::from).unwrap_or_default();
        let out = storage::tar::extract(&archive, &dir)?;
        std::fs::remove_file(&archive)?;
        Ok::<_, std::io::Error>(out)
    })
    .await;
    match result {
        Ok(Ok(out)) => println!("extracted {} files", out.files),
        Ok(Err(e)) => eprintln!("darkp2p: kept the archive, not unpacked: {e}"),
        Err(e) => eprintln!("darkp2p: kept the archive, not unpacked: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|a| (*a).to_owned()).collect()
    }

    #[test]
    fn open_hands_over_links_or_absolute_paths() {
        let link = "https://darkp2p.com/#0123456789abcdef0123456789abcdef:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
        assert_eq!(open_args(&[link]).unwrap(), [link]);
        assert_eq!(open_args(&["darkp2p://x#y"]).unwrap(), ["darkp2p://x#y"]);
        let here = env!("CARGO_MANIFEST_DIR");
        let got = open_args(&[here, "Cargo.toml"]).unwrap();
        assert_eq!(got[0], "--send");
        assert_eq!(got.len(), 3);
        assert!(
            got[1..]
                .iter()
                .all(|p| std::path::Path::new(p).is_absolute())
        );
        assert!(open_args(&[]).is_err());
        assert!(open_args(&["--tor"]).is_err());
        assert!(open_args(&["/no/such/file/here"]).is_err());
    }

    #[test]
    fn arguments() {
        let (c, o) = parse(&args(&["send", "L", "a", "b", "--relay", "--timeout", "9"])).unwrap();
        assert_eq!(c, Command::Send);
        assert_eq!(o.link.as_deref(), Some("L"));
        assert_eq!(o.paths, [PathBuf::from("a"), PathBuf::from("b")]);
        assert!(o.relay && !o.tor);
        assert_eq!(o.timeout, Some(9));
        let (_, o) = parse(&args(&[
            "receive",
            "L",
            "--dir",
            "d",
            "--count",
            "2",
            "--socks",
            "127.0.0.1:9150",
        ]))
        .unwrap();
        assert_eq!(o.count, Some(2));
        assert!(o.tor && !o.extract);
        assert_eq!(o.socks, Some("127.0.0.1:9150".parse().unwrap()));
        let (_, o) = parse(&args(&["receive", "L", "--extract"])).unwrap();
        assert!(o.extract);
        for bad in [
            &["send", "L"][..],
            &["receive"][..],
            &["receive", "L", "x"][..],
            &["receive", "L", "--count", "0"][..],
            &["send", "L", "f", "--dir", "d"][..],
            &["send", "L", "f", "--extract"][..],
            &["send", "L", "f", "--socks", "nohost"][..],
            &["link", "x"][..],
            &["fly"][..],
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn an_interrupted_file_is_offered_again() {
        let mut outbox = Outbox {
            files: vec![PathBuf::from("a"), PathBuf::from("b")],
            next: 1,
            in_flight: true,
            prepared: false,
            offering: false,
        };
        outbox.requeue();
        assert_eq!((outbox.next, outbox.in_flight), (0, false));
        // An item prepared for an offer the room did not take is opened afresh.
        outbox.prepared = true;
        outbox.requeue();
        assert!(!outbox.prepared);
        outbox.requeue(); // nothing on its way: no change
        assert_eq!(outbox.next, 0);
    }

    #[test]
    fn control_lines() {
        assert_eq!(parse_control("hide-ip on"), Some(Control::HideIp(true)));
        assert_eq!(parse_control("  tor   off "), Some(Control::Tor(false)));
        for bad in ["", "tor", "tor yes", "tor on now", "vpn on"] {
            assert_eq!(parse_control(bad), None, "{bad:?}");
        }
    }
}
