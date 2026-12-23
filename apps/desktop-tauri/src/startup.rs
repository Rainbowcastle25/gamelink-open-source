//! Say why GameLink cannot start. Nothing else can: there is no window yet, and
//! a Windows release build has no console.
use crate::host::ProfileLock;
use std::path::{Path, PathBuf};

pub const TITLE: &str = "GameLink could not start";
const CREATE_IDENTITY: &str = "Create a new identity";

#[derive(Debug, PartialEq)]
pub enum Reason {
    AlreadyRunning,
    /// identity.json is intact but was protected by another PC or account.
    LockedIdentity(String),
    Other(String),
}

#[derive(Debug, PartialEq)]
pub struct Failure {
    pub reason: Reason,
    pub dir: Option<PathBuf>,
}

impl Failure {
    pub fn other(reason: impl Into<String>, dir: Option<&Path>) -> Self {
        Self {
            reason: Reason::Other(reason.into()),
            dir: dir.map(Path::to_owned),
        }
    }

    fn message(&self) -> Message {
        let folder = self
            .dir
            .as_ref()
            .map(|dir| format!("\n\nGameLink's folder: {}", dir.display()))
            .unwrap_or_default();
        match &self.reason {
            Reason::AlreadyRunning => Message {
                text: format!(
                    "GameLink is already running. Use the window that is already open.{folder}"
                ),
                action: None,
            },
            Reason::LockedIdentity(_) => Message {
                text: format!(
                    "This account cannot unlock GameLink's saved identity. That happens when the \
                     folder was copied from another PC or account, Windows was reinstalled, or the \
                     file is damaged.\n\n\
                     You can create a new identity. The old file is renamed, not deleted. \
                     Afterwards, each host must approve this device again, and you may need to \
                     import your servers and set up the games you host again.{folder}"
                ),
                action: Some(CREATE_IDENTITY),
            },
            Reason::Other(reason) => Message {
                text: format!("{reason}{folder}"),
                action: None,
            },
        }
    }
}

pub struct Message {
    pub text: String,
    /// A button next to Close. `show` returns whether it was chosen.
    pub action: Option<&'static str>,
}

/// Opens the profile, explaining each failure. `None` means GameLink must exit.
pub fn open<T>(
    mut open: impl FnMut() -> Result<T, Failure>,
    mut show: impl FnMut(&Message) -> bool,
) -> Option<T> {
    loop {
        let failure = match open() {
            Ok(opened) => return Some(opened),
            Err(failure) => failure,
        };
        // The folder belongs to the running instance, including its log.
        if let (Some(dir), Reason::LockedIdentity(error) | Reason::Other(error)) =
            (&failure.dir, &failure.reason)
        {
            crate::host::write_log(dir, &format!("[error] could not start: {error}"));
        }
        let refused = failure
            .dir
            .as_ref()
            .and_then(|dir| std::fs::read(dir.join("identity.json")).ok());
        let message = failure.message();
        if !show(&message) || message.action.is_none() {
            return None;
        }
        let dir = failure.dir.as_deref()?;
        if let Err(failure) = set_aside_identity(dir, refused) {
            show(&failure.message());
            return None;
        }
    }
}

/// Keeps the refused file under a new name, in case its account becomes
/// available. The question can stay open for a long time, so another instance
/// may have created a new identity since, and hosts may have approved it. That
/// one is left alone and the caller tries to open it.
fn set_aside_identity(dir: &Path, refused: Option<Vec<u8>>) -> Result<(), Failure> {
    let _profile = ProfileLock::acquire(dir)?;
    let path = dir.join("identity.json");
    if std::fs::read(&path).ok() != refused {
        return Ok(());
    }
    let day = chrono::Local::now().format("%Y-%m-%d");
    let target = (1..)
        .map(|n| dir.join(format!("identity-old-{day}-{n}.json")))
        .find(|path| path.symlink_metadata().is_err())
        .expect("unbounded names");
    std::fs::rename(path, target).map_err(|error| {
        let reason = format!("Could not rename the old identity.json: {error}");
        Failure::other(reason, Some(dir))
    })
}

#[cfg(not(windows))]
pub fn show(message: &Message) -> bool {
    use gtk::prelude::*;
    if !gtk::is_initialized() {
        eprintln!("{TITLE}: {}", message.text);
        return false;
    }
    let dialog = gtk::MessageDialog::new(
        None::<&gtk::Window>,
        gtk::DialogFlags::MODAL,
        gtk::MessageType::Error,
        gtk::ButtonsType::None,
        TITLE,
    );
    dialog.set_title("GameLink");
    dialog.set_secondary_text(Some(&message.text));
    dialog.add_button("Close", gtk::ResponseType::Close);
    if let Some(action) = message.action {
        dialog.add_button(action, gtk::ResponseType::Accept);
    }
    dialog.set_default_response(gtk::ResponseType::Close);
    let accepted = dialog.run() == gtk::ResponseType::Accept;
    dialog.close();
    // Take the closed dialog off the screen: no event loop runs from here on.
    while gtk::events_pending() {
        gtk::main_iteration();
    }
    accepted
}

#[cfg(windows)]
pub fn show(message: &Message) -> bool {
    use windows::{
        core::HSTRING,
        Win32::UI::WindowsAndMessaging::{
            MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MB_YESNO,
        },
    };
    // A message box has fixed buttons, so the question goes into the text.
    let (text, buttons) = match message.action {
        Some(action) => (
            format!("{}\n\n{action}?", message.text),
            MB_YESNO | MB_DEFBUTTON2,
        ),
        None => (message.text.clone(), MB_OK),
    };
    let (text, title) = (HSTRING::from(text), HSTRING::from(TITLE));
    // Both strings outlive the call, which returns once the box is closed.
    unsafe {
        MessageBoxW(
            None,
            &text,
            &title,
            buttons | MB_ICONERROR | MB_SETFOREGROUND,
        ) == IDYES
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_is_shown_once_with_its_folder_and_logged() {
        let dir = tempfile::tempdir().unwrap();
        let mut shown = Vec::new();
        let opened = open(
            || -> Result<(), _> { Err(Failure::other("the disk is full", Some(dir.path()))) },
            |message| {
                assert!(message.action.is_none());
                shown.push(message.text.clone());
                false
            },
        );
        assert!(opened.is_none());
        assert_eq!(shown.len(), 1);
        assert!(shown[0].starts_with("the disk is full"));
        assert!(shown[0].contains(dir.path().to_str().unwrap()));
        let log = std::fs::read_to_string(dir.path().join("gamelink.log")).unwrap();
        assert!(log.contains("could not start: the disk is full"));
    }

    #[test]
    fn a_second_instance_is_told_so_and_leaves_the_folder_alone() {
        let dir = tempfile::tempdir().unwrap();
        let failure = || Failure {
            reason: Reason::AlreadyRunning,
            dir: Some(dir.path().to_owned()),
        };
        let mut text = String::new();
        let show = |message: &Message| {
            text.clone_from(&message.text);
            false
        };
        assert!(open(|| -> Result<(), _> { Err(failure()) }, show).is_none());
        assert!(text.starts_with("GameLink is already running."));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_locked_identity_is_only_replaced_on_request_and_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let identity = dir.path().join("identity.json");
        std::fs::write(&identity, "locked").unwrap();
        let attempt = || {
            if identity.exists() {
                Err(Failure {
                    reason: Reason::LockedIdentity("wrong account".into()),
                    dir: Some(dir.path().to_owned()),
                })
            } else {
                Ok("opened")
            }
        };
        assert_eq!(open(attempt, |_| false), None);
        assert_eq!(std::fs::read_to_string(&identity).unwrap(), "locked");

        for copies in 1..=2 {
            std::fs::write(&identity, "locked").unwrap();
            let accept = |message: &Message| message.action == Some(CREATE_IDENTITY);
            assert_eq!(open(attempt, accept), Some("opened"));
            let kept: Vec<_> = std::fs::read_dir(dir.path())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.to_string_lossy().contains("identity-old-"))
                .collect();
            assert_eq!(kept.len(), copies);
            for path in kept {
                assert_eq!(std::fs::read_to_string(path).unwrap(), "locked");
            }
        }
    }

    #[test]
    fn an_identity_created_while_the_question_was_open_is_not_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let identity = dir.path().join("identity.json");
        let attempt = || match std::fs::read_to_string(&identity).unwrap().as_str() {
            "locked" => Err(Failure {
                reason: Reason::LockedIdentity("wrong account".into()),
                dir: Some(dir.path().to_owned()),
            }),
            _ => Ok("opened"),
        };
        for still_running in [false, true] {
            std::fs::write(&identity, "locked").unwrap();
            let mut other = None;
            let mut shown = Vec::new();
            let opened = open(attempt, |message| {
                shown.push(message.text.clone());
                if message.action.is_some() {
                    std::fs::write(&identity, "approved by hosts").unwrap();
                    if still_running {
                        other = ProfileLock::acquire(dir.path()).unwrap();
                    }
                }
                true
            });
            assert_eq!(opened, (!still_running).then_some("opened"));
            assert_eq!(shown.len(), if still_running { 2 } else { 1 });
            if still_running {
                assert!(shown[1].starts_with("GameLink is already running."));
            }
            let kept = std::fs::read_to_string(&identity).unwrap();
            assert_eq!(kept, "approved by hosts");
        }
    }
}
