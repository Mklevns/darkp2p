# Pinned public keys of the desktop releases

Two keys, kept apart (decision D-3 in `docs/improvements/PLAN.md`):

| File | Key | Signs | Private half |
|---|---|---|---|
| `release.pub` | release key (minisign) | `SHA256SUMS.txt` of each release, as `SHA256SUMS.txt.minisig` | offline, with the maintainer only |
| `updater.pub` | updater key (Tauri, minisign format) | each installer, as `<installer>.sig`, and so `latest.json` | the `TAURI_SIGNING_PRIVATE_KEY` secret of the `desktop-release` environment |
| `release-gpg.asc` (optional) | OpenPGP key | `SHA256SUMS.txt.asc` | offline, with the maintainer |

`desktop/packaging/verify.sh` and `scripts/publish-desktop.sh` check
against these files, and the release workflow refuses to run without
`updater.pub`. A new key is a reviewed change to this directory.
`updater.pub` is compiled into the app (`desktop/app/build.rs`): a build
without it works, and says that it cannot update itself.
`scripts/publish-desktop.sh` publishes both keys at
`https://darkp2p.com/downloads/keys/`.

When `release.pub` is added, print its last line (the key) in
`public/download.html`, in place of the "No desktop release has been signed
yet" text, and in the root `README.md`: `test/static.test.mjs` fails until
all three agree.

`onion-host` (optional) is one line: the onion address of the site, such as
`<56 characters>.onion`. It is compiled into the app too, and in Tor mode the
updater then asks the onion service instead of reaching darkp2p.com through
an exit.

## Making the keys (once)

The release key, on the maintainer's own machine, never in CI:

```bash
minisign -G -p desktop/packaging/keys/release.pub -s ~/.minisign/darkp2p-release.key
```

The updater key, anywhere with the Tauri CLI (`cargo install tauri-cli --version 2.13.0 --locked`):

```bash
cargo tauri signer generate -w ~/.tauri/darkp2p-updater.key
```

It prints the public key in base64; `updater.pub` is that decoded:

```bash
base64 -d < ~/.tauri/darkp2p-updater.key.pub > desktop/packaging/keys/updater.pub
```

Then, in GitHub: Settings > Environments > New environment `desktop-release`,
with a required reviewer and deployments limited to tags `desktop-v*`. Add
two environment secrets there (not repository secrets):
`TAURI_SIGNING_PRIVATE_KEY` (the content of `~/.tauri/darkp2p-updater.key`)
and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. Keep an offline copy of the updater
key: a lost key means installed apps can no longer verify updates.
