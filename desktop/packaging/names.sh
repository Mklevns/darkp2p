# shellcheck shell=bash
# The fixed artifact names of desktop release <version>, one per line, in the
# order the release scripts rely on: NSIS, MSI, AppImage, .deb, .rpm.
# Sourced by assemble.sh and verify.sh; the workflow renames Tauri's bundles
# to these.
installer_names() {
  local v=$1
  printf '%s\n' \
    "darkp2p-$v-windows-x64-setup.exe" \
    "darkp2p-$v-windows-x64.msi" \
    "darkp2p-$v-linux-x86_64.AppImage" \
    "darkp2p-$v-linux-amd64.deb" \
    "darkp2p-$v-linux-x86_64.rpm"
}
