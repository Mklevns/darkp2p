use std::process::Command;

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_darkp2p"))
        .args(args)
        .output()
        .expect("the darkp2p binary runs")
}

#[test]
fn version_prints_the_crate_version() {
    for flag in ["--version", "-V"] {
        let out = run(&[flag]);
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            format!("darkp2p {}\n", env!("CARGO_PKG_VERSION"))
        );
    }
}

#[test]
fn help_goes_to_stdout() {
    let out = run(&["--help"]);
    assert!(out.status.success());
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .starts_with("usage: darkp2p link")
    );
}

#[test]
fn anything_else_is_a_usage_error() {
    for args in [
        &[][..],
        &["send", "file"][..],
        &["receive"][..],
        &["receive", "L", "--count", "0"][..],
        &["--version", "x"][..],
    ] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty());
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(err.starts_with("darkp2p: "), "{err}");
        assert!(err.contains("usage: darkp2p link"), "{err}");
    }
}

#[test]
fn a_link_without_its_fragment_is_refused_before_any_connection() {
    for link in [
        "https://darkp2p.com/",
        "#room:key",
        "https://darkp2p.com/#00:x",
    ] {
        let out = run(&["receive", link]);
        assert_eq!(out.status.code(), Some(1), "{link}");
        assert!(
            String::from_utf8(out.stderr)
                .unwrap()
                .contains("not a room link")
        );
    }
}

#[test]
fn link_prints_a_fresh_room_link() {
    let a = run(&["link", "--origin", "http://127.0.0.1:8080"]);
    let b = run(&["link"]);
    assert!(a.status.success() && b.status.success());
    let a = String::from_utf8(a.stdout).unwrap();
    let b = String::from_utf8(b.stdout).unwrap();
    assert!(a.starts_with("http://127.0.0.1:8080/#"), "{a}");
    assert!(b.starts_with("https://darkp2p.com/#"), "{b}");
    assert!(protocol::link::RoomLink::parse(a.trim()).is_some());
    assert_ne!(a[a.find('#').unwrap()..], b[b.find('#').unwrap()..]);
    let bad = run(&["link", "--origin", "http://example.com"]);
    assert_eq!(bad.status.code(), Some(2));
}
