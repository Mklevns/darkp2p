//! The words of native notifications. Notification text can be synced to the
//! user's other devices and shown on a lock screen, so it never holds a file
//! name unless the user turned that on, and never a chat message's text.

/// Something worth a notification.
#[derive(Clone, PartialEq, Eq)]
pub enum Alert {
    /// The peer offers a file.
    Offered {
        name: String,
    },
    Saved {
        name: String,
    },
    Delivered {
        name: String,
    },
    /// A transfer stopped without the file arriving.
    Failed,
    /// A chat message arrived (its text is never shown).
    Chat,
    /// The peer joined the room.
    PeerJoined,
    ProActive,
    ProPartiallyPaid,
    ProExpired,
}

impl std::fmt::Debug for Alert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Offered { .. } => "Offered(***)",
            Self::Saved { .. } => "Saved(***)",
            Self::Delivered { .. } => "Delivered(***)",
            Self::Failed => "Failed",
            Self::Chat => "Chat",
            Self::PeerJoined => "PeerJoined",
            Self::ProActive => "ProActive",
            Self::ProPartiallyPaid => "ProPartiallyPaid",
            Self::ProExpired => "ProExpired",
        })
    }
}

/// A notification's title and body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    pub title: &'static str,
    pub body: String,
}

/// Longest file name shown when names are allowed.
const MAX_SHOWN_NAME: usize = 80;

fn shown(name: &str) -> String {
    // Direction-changing and invisible characters could make the name read
    // as something else; control characters break the line.
    let clean: String = storage::names::safe_file_name(name);
    match clean.char_indices().nth(MAX_SHOWN_NAME) {
        Some((cut, _)) => format!("{}…", &clean[..cut]),
        None => clean,
    }
}

/// `show_names`: the user allowed file names in notifications.
pub fn text(alert: &Alert, show_names: bool) -> Text {
    let named = |name: &str, without: &str| {
        if show_names {
            shown(name)
        } else {
            without.to_owned()
        }
    };
    match alert {
        Alert::Offered { name } => Text {
            title: "Incoming file",
            body: if show_names {
                format!("Your peer wants to send {}.", shown(name))
            } else {
                "Your peer wants to send a file.".to_owned()
            },
        },
        Alert::Saved { name } => Text {
            title: "File received",
            body: named(name, "A file was saved."),
        },
        Alert::Delivered { name } => Text {
            title: "File sent",
            body: named(name, "Your peer received the file."),
        },
        Alert::Failed => Text {
            title: "Transfer stopped",
            body: "The file did not arrive. Open darkp2p for details.".to_owned(),
        },
        Alert::Chat => Text {
            title: "New message",
            body: "Your peer sent a message.".to_owned(),
        },
        Alert::PeerJoined => Text {
            title: "Peer connected",
            body: "Compare the safety number before sending.".to_owned(),
        },
        Alert::ProActive => Text {
            title: "Pro is active",
            body: "The token was saved. It applies the next time you join a room.".to_owned(),
        },
        Alert::ProPartiallyPaid => Text {
            title: "Payment incomplete",
            body: "Less than the invoice amount arrived. Complete the payment to get the token."
                .to_owned(),
        },
        Alert::ProExpired => Text {
            title: "Pro claim expired",
            body: "No token was issued within 48 hours of the checkout.".to_owned(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAME: &str = "tax-return-2026.pdf";

    fn all(name: &str) -> Vec<Alert> {
        vec![
            Alert::Offered { name: name.into() },
            Alert::Saved { name: name.into() },
            Alert::Delivered { name: name.into() },
            Alert::Failed,
            Alert::Chat,
            Alert::PeerJoined,
            Alert::ProActive,
            Alert::ProPartiallyPaid,
            Alert::ProExpired,
        ]
    }

    #[test]
    fn no_file_name_unless_allowed() {
        for alert in all(NAME) {
            let t = text(&alert, false);
            assert!(!t.body.contains("tax-return"), "{alert:?}: {t:?}");
            assert!(!format!("{alert:?}").contains("tax-return"));
        }
        let named = all(NAME)
            .iter()
            .filter(|a| text(a, true).body.contains(NAME))
            .count();
        assert_eq!(named, 3);
    }

    #[test]
    fn allowed_names_are_cleaned_and_cut() {
        let t = text(
            &Alert::Saved {
                name: "photo\u{202E}gpj.exe".into(),
            },
            true,
        );
        assert_eq!(t.body, "photogpj.exe");
        let t = text(
            &Alert::Saved {
                name: "a\nb".into(),
            },
            true,
        );
        assert_eq!(t.body, "a_b");
        let long = "é".repeat(150);
        let t = text(&Alert::Delivered { name: long }, true);
        assert_eq!(t.body.chars().count(), MAX_SHOWN_NAME + 1);
        assert!(t.body.ends_with('…'));
    }
}
