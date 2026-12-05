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
            .starts_with("usage: darkp2p send")
    );
}

#[test]
fn anything_else_is_a_usage_error() {
    for args in [
        &[][..],
        &["send", "file"][..],
        &["receive", "#room:key"][..],
        &["--version", "x"][..],
    ] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty());
        assert!(
            String::from_utf8(out.stderr)
                .unwrap()
                .starts_with("usage: darkp2p send")
        );
    }
}
