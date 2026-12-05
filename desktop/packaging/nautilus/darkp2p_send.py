# "Send with darkp2p" in Nautilus (Files) for every user, installed by the
# .deb and .rpm (Phase D5). Nautilus loads it when nautilus-python is
# installed (python3-nautilus on Debian and Ubuntu, nautilus-python on Fedora).
#
# A user who turned on the entry in darkp2p's Settings already has it as a
# Nautilus script with the same label: then this extension adds nothing, so
# the entry never shows twice.
import os

from gi.repository import Gio, GObject, Nautilus

APP = "/usr/bin/darkp2p-app"
LABEL = "Send with darkp2p"


def _user_script():
    data = os.environ.get("XDG_DATA_HOME", "")
    if not os.path.isabs(data):
        data = os.path.join(os.path.expanduser("~"), ".local", "share")
    return os.path.join(data, "nautilus", "scripts", LABEL)


class Darkp2pSend(GObject.GObject, Nautilus.MenuProvider):
    def _send(self, _item, paths):
        # No shell: each path is one argument. GLib reaps the process; a
        # second app hands the paths to the running one and exits.
        Gio.Subprocess.new([APP, "--send", *paths], Gio.SubprocessFlags.NONE)

    def get_file_items(self, *args):
        files = args[-1]
        if os.path.exists(_user_script()):
            return []
        paths = [f.get_location().get_path() for f in files]
        if not paths or any(p is None for p in paths):
            # Only local files and folders: darkp2p reads them from disk.
            return []
        item = Nautilus.MenuItem(name="Darkp2pSend::send", label=LABEL)
        item.connect("activate", self._send, paths)
        return [item]
