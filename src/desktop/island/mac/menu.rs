//! The island's own menu: the project a message waiting in the inbox is started in, picked natively.
use crate::desktop::island::card::Interaction;
use crate::proto::ProjectPick;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, sel};
use objc2_app_kit::{NSMenu, NSMenuItem, NSView};
use objc2_foundation::{NSObject, NSObjectProtocol, NSPoint, NSString};
use std::sync::mpsc::Sender;

pub(super) struct ChooserIvars {
    message_id: String,
    projects: Vec<ProjectPick>,
    sender: Sender<Interaction>,
    message_link: bool,
}

define_class!(
    // SAFETY: The selector has the native NSMenuItem sender signature and runs on the main thread.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = ChooserIvars]
    #[name = "ReasonIslandProjectChooser"]
    pub(super) struct Chooser;

    unsafe impl NSObjectProtocol for Chooser {}

    impl Chooser {
        #[unsafe(method(chosen:))]
        fn chosen(&self, sender: &NSMenuItem) {
            let ivars = self.ivars();
            if let Some(project) = usize::try_from(sender.tag()).ok().and_then(|n| ivars.projects.get(n)) {
                let _ = ivars.sender.send(if ivars.message_link { Interaction::OpenMessage { message_id: ivars.message_id.clone(), project: Some(project.name.clone()) } } else { picked(&ivars.message_id, project) });
            }
        }
    }
);

impl Chooser {
    fn new(
        mtm: MainThreadMarker,
        message_id: &str,
        projects: &[ProjectPick],
        sender: Sender<Interaction>,
        message_link: bool,
    ) -> Retained<Self> {
        let ivars = ChooserIvars { message_id: message_id.into(), projects: projects.to_vec(), sender, message_link };
        let allocated = Self::alloc(mtm).set_ivars(ivars);
        // SAFETY: NSObject's initializer accepts this newly allocated subclass.
        unsafe { msg_send![super(allocated), init] }
    }
}

/// What picking `project` for message `message_id` does: starts it there, as its person chose.
fn picked(message_id: &str, project: &ProjectPick) -> Interaction {
    Interaction::Start { message_id: message_id.into(), project: Some(project.name.clone()) }
}

/// A project as the menu lists it: its name, and the agent its session would be started in.
fn title(project: &ProjectPick) -> String {
    let shown = match project.agent.as_str() {
        "codex" => "Codex",
        crate::hosts::agent::AGY => "AGY",
        _ => "CC",
    };
    format!("{} · {shown}", project.name)
}

/// Pops up `projects` under `view`, to pick the one message `message_id` is started in: the one picked comes through
/// `sender` (`Start` in it); none, when the menu is dismissed. Returns the menu's target, to be kept as long as the
/// menu may still answer: a menu item doesn't keep its own.
pub(super) fn pick(
    mtm: MainThreadMarker,
    view: &NSView,
    message_id: &str,
    projects: &[ProjectPick],
    sender: Sender<Interaction>,
    message_link: bool,
    lang: crate::i18n::Lang,
) -> Retained<Chooser> {
    let chooser = Chooser::new(mtm, message_id, projects, sender, message_link);
    let menu =
        NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(lang.pick("选项目后新开", "Choose Project")));
    menu.setAutoenablesItems(false);
    for (n, project) in projects.iter().enumerate() {
        // SAFETY: `chosen:` is the chooser's own selector, with the native NSMenuItem sender signature.
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(&title(project)),
                Some(sel!(chosen:)),
                &NSString::new(),
            )
        };
        // SAFETY: The chooser answers `chosen:`; it is kept alive by the caller while the menu may answer.
        unsafe { item.setTarget(Some(&chooser)) };
        item.setTag(n as isize);
        item.setEnabled(true);
        menu.addItem(&item);
    }
    // Hanging from the button, as a pop-up button's menu does.
    let below = NSPoint::new(0.0, if view.isFlipped() { view.bounds().size.height + 4.0 } else { -4.0 });
    menu.popUpMenuPositioningItem_atLocation_inView(None, below, Some(view));
    chooser
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_picked_starts_its_message_there() {
        let claude = ProjectPick { name: "web".into(), agent: "claude".into() };
        assert_eq!(picked("m", &claude), Interaction::Start { message_id: "m".into(), project: Some("web".into()) });
        let agy = ProjectPick { name: "api".into(), agent: crate::hosts::agent::AGY.into() };
        assert_eq!(title(&agy), "api · AGY");
    }
}
