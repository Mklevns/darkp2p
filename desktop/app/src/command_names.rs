// The window's IPC allowlist: every command the UI may call, and nothing
// else. build.rs makes an `allow-<name>` permission of each, and
// capabilities/main.json grants exactly those (checked by a test in main.rs).
// Included by build.rs as well as by the app, so it is a plain list.

pub const COMMANDS: &[&str] = &[
    "get_state",
    "new_room",
    "open_link",
    "answer_join",
    "leave_room",
    "pick_files",
    "pick_folder",
    "cancel_send",
    "clear_queue",
    "cancel_receive",
    "send_chat",
    "set_privacy",
    "update_settings",
    "choose_download_dir",
    "open_download_dir",
    "reconnect",
    "resume_relay",
    "qr_code",
    "save_token",
    "clear_token",
    "pro_checkout",
    "set_file_manager",
    "check_update",
    "install_update",
];
