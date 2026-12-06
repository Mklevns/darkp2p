# Updater test fixtures

Used by the end-to-end tests in `src/update.rs`. Nothing here is a real key
or a real installer.

| File | What |
|---|---|
| `darkp2p-1.0.1-linux-x86_64.AppImage` | 70 bytes that start like an ELF file |
| `updater.pub` | the public half of a throwaway minisign key; the private half was discarded |
| `good.sig` | that key's signature of the file, trusted comment `...version:1.0.1` |
| `signed-for-1.0.0.sig` | the same key and file, trusted comment `...version:1.0.0` |
| `other-key.sig` | a second throwaway key's signature of the file |

To make new ones: `minisign -G -W` twice, then
`minisign -S -s <key> -m <file> -t "$(printf 'timestamp:1\tfile:<file>\tversion:1.0.1')"`.
